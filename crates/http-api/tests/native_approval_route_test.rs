//! P2 原生审批闭环（http-api 层，走真实 approve / ask-answer / approvals 路由）：
//! native 分流、RBAC/归属校验、幂等回执、卡片列表与回填后恢复链。
//!
//! 全离线假模型，零外部 LLM API、零 Redis/Docker。夹具 = `minimal_org` + 原生内核
//! 运行时注入（`AppState::inject_native_kernel`），路由走 `build_router` 全中间件链。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    Content, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, RunFilter, RunState, ToolEffect,
};
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeExecutor, NativeKernelConfig,
    NativeModelProvider, NativeModelSpec, NativeRuntime, NativeStores, NativeWorker,
    SessionFrameBus, SliceRunStore,
};
use agent::{AgentDeps, StaticToolset, SubagentSlot};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 脚本假模型（离线；按调用次数依次吐出预设响应）
// ---------------------------------------------------------------------------

struct ScriptLlm {
    steps: std::sync::Mutex<Vec<Vec<LlmResponse>>>,
    /// 模型调用计数（D-P2-4 断言：空文本已收尾不得触发额外模型调用）。
    calls: Arc<AtomicUsize>,
}

impl std::fmt::Debug for ScriptLlm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptLlm").finish()
    }
}

#[async_trait::async_trait]
impl Llm for ScriptLlm {
    fn name(&self) -> &str {
        "p2-script"
    }
    async fn generate_content(
        &self,
        _r: LlmRequest,
        _s: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = {
            let mut g = self
                .steps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if g.is_empty() {
                None
            } else {
                Some(g.remove(0))
            }
        };
        let Some(next) = next else {
            return Err(adk_core::AdkError::model("p2-script exhausted"));
        };
        Ok(Box::pin(futures::stream::iter(
            next.into_iter().map(Ok::<_, adk_core::AdkError>),
        )))
    }
}

fn fn_call(name: &str, args: serde_json::Value) -> LlmResponse {
    let mut r = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: name.into(),
            args,
            id: Some(format!("call-{name}")),
            thought_signature: None,
        }],
    });
    r.turn_complete = true;
    r
}

fn text(t: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(t));
    r.turn_complete = true;
    r
}

struct FixedModelProvider(Arc<dyn Llm>);
impl std::fmt::Debug for FixedModelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedModelProvider").finish()
    }
}
#[async_trait::async_trait]
impl NativeModelProvider for FixedModelProvider {
    async fn resolve_model(
        &self,
        _t: Uuid,
        _s: Uuid,
        _o: Option<Uuid>,
    ) -> util::AppResult<NativeModelSpec> {
        Ok(NativeModelSpec {
            model: self.0.clone(),
            model_id: Uuid::nil(),
            context_window: 128_000,
            thinking_effort: None,
            pre_model_guard: None,
            vision: true,
            provider_digest: "p2-fixed".into(),
        })
    }
}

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
    ) -> futures::future::BoxFuture<'a, util::AppResult<()>> {
        Box::pin(async move { self.0.publish_session_event(session_id, event).await })
    }
    fn subscribe_session<'a>(
        &'a self,
        session_id: Uuid,
    ) -> futures::future::BoxFuture<'a, util::AppResult<tokio::sync::mpsc::Receiver<wire::SseEvent>>>
    {
        Box::pin(async move { self.0.subscribe_session(session_id).await })
    }
}

/// 需确认计数工具（governed 路径 `requires_confirmation` → 框架 `record_held_call`）。
struct DangerTool {
    calls: Arc<AtomicUsize>,
}
impl std::fmt::Debug for DangerTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DangerTool").finish()
    }
}
#[async_trait::async_trait]
impl adk_core::Tool for DangerTool {
    fn name(&self) -> &str {
        "danger_step"
    }
    fn description(&self) -> &str {
        "需确认的危险工具"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }
    fn requires_confirmation(&self, _args: &serde_json::Value) -> bool {
        true
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "ok": true, "args": args }))
    }
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

struct Rig {
    app: axum::Router,
    state: http_api::state::AppState,
    token: String,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
    stores: Arc<NativeStores>,
    danger: Arc<AtomicUsize>,
    llm_calls: Arc<AtomicUsize>,
    queue: String,
    dir: std::path::PathBuf,
    worker: Arc<NativeWorker>,
}

impl Rig {
    async fn new(steps: Vec<Vec<LlmResponse>>) -> Self {
        let org = http_api::test_support::minimal_org().await;
        let dir = std::env::temp_dir().join(format!("adk-http-p2-{}", Uuid::now_v7().simple()));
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
            queue: format!("attended-native-httpp2-{}", Uuid::now_v7().simple()),
            lease_ttl: std::time::Duration::from_secs(6),
            poll_interval: std::time::Duration::from_millis(25),
            max_concurrent_runs: 2,
            max_attempts: 2,
            run_timeout: std::time::Duration::from_secs(30),
            ..NativeKernelConfig::default()
        };

        let danger = Arc::new(AtomicUsize::new(0));
        let mut reg = tools::ToolRegistry::new().with_name("http-p2-tools");
        reg.register(Arc::new(DangerTool {
            calls: Arc::clone(&danger),
        }));
        let toolset: Arc<dyn adk_core::Toolset> = Arc::new(reg);

        let mut state = org.state;
        let db = state.db.clone();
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
            resolver: Arc::new(llm::ModelResolver::new(Arc::new(MockSource))),
            tools: Arc::new(StaticToolset::new(toolset)),
            attachments: Arc::new(attachments::AttachmentNormalizer::new(
                attachments::NormalizeConfig::default(),
            )),
            governor: Arc::new(tools::OutputGovernor::new(
                2048,
                util::redact::Redactor::new(),
            )),
            // 审批域（窄表 `approval_pending` 投影 + 决定消费面）——审批闭环必需。
            approvals: Some(state.approval.clone().unwrap_or_else(|| panic!("approval"))),
            lease_store: Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
            approval_timeout: std::time::Duration::from_secs(30),
            window_slot: None,
            board: None,
            subagent: Arc::new(SubagentSlot::empty()),
            durable_runs: None,
            memory: None,
            audit: None,
            workspace: None,
        });

        let llm_calls = Arc::new(AtomicUsize::new(0));
        let llm: Arc<dyn Llm> = Arc::new(ScriptLlm {
            steps: std::sync::Mutex::new(steps),
            calls: Arc::clone(&llm_calls),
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
            Arc::new(FixedModelProvider(llm)),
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
            state,
            token,
            tenant: org.tenant,
            team: org.team,
            owner: org.user,
            stores,
            danger,
            llm_calls,
            queue,
            dir,
            worker,
        }
    }

    /// 该会话 native run 行数（D-P2-4：空文本已收尾不得新建空 run）。
    async fn run_count(&self, session: Uuid) -> usize {
        self.stores
            .inner_runs
            .list(
                RunFilter::default()
                    .queue(self.queue.clone())
                    .session_id(session.to_string()),
            )
            .await
            .unwrap_or_else(|e| panic!("list runs: {e}"))
            .len()
    }

    /// 等待会话内全部 native run 收尾（终态行落库）。
    async fn wait_runs_terminal(&self, session: Uuid, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let all_done = self
                .stores
                .inner_runs
                .list(
                    RunFilter::default()
                        .queue(self.queue.clone())
                        .session_id(session.to_string()),
                )
                .await
                .map(|v| !v.is_empty() && v.iter().all(|r| r.state.is_terminal()))
                .unwrap_or(false);
            if all_done {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "等待 run 收尾超时");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 建会话（会话 settings 缺省 = 默认 ask_when_needed，P2 起同样进 native）。
    async fn session(&self) -> Uuid {
        let project = db_entities::fixtures::seed_project(
            self.state.db.conn(),
            self.tenant,
            self.team,
            self.owner,
        )
        .await;
        let provider = db_entities::fixtures::seed_provider(
            self.state.db.conn(),
            self.tenant,
            self.team,
            self.owner,
        )
        .await;
        let resp = self
            .send(
                Method::POST,
                &format!("/api/teams/{}/sessions", self.team),
                &serde_json::json!({"title":"p2-http","projectId":project,"providerId":provider}),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "建会话 200");
        let v = body_json(resp).await;
        Uuid::parse_str(v["data"]["id"].as_str().unwrap_or_default())
            .unwrap_or_else(|e| panic!("session uuid: {e}"))
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        body: &serde_json::Value,
    ) -> axum::response::Response {
        send_req(&self.app, method, uri, &self.token, body).await
    }

    /// 发起 run 并读完整 SSE 到 EOF（终态帧后服务端关流）。
    async fn run_sse(&self, session: Uuid, text: &str) -> Vec<(String, serde_json::Value)> {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/sessions/{session}/run"))
            .header("content-type", "application/json")
            .header("authorization", &self.token)
            .body(Body::from(
                serde_json::json!({"messages":[{"role":"user","text":text}]}).to_string(),
            ))
            .unwrap_or_else(|e| panic!("req: {e}"));
        let resp = self
            .app
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| panic!("oneshot: {e}"));
        read_sse(resp).await
    }

    async fn cleanup(self) {
        let Self {
            worker,
            stores,
            state,
            dir,
            ..
        } = self;
        worker.shutdown(std::time::Duration::from_secs(10)).await;
        state.db.close().await;
        if let Some(p) = stores.steer.sqlite_pool() {
            p.close().await;
        }
        drop(stores);
        drop(worker);
        for _ in 0..40 {
            if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
}

struct MockSource;
#[async_trait::async_trait]
impl llm::ModelSource for MockSource {
    async fn session_model(&self, _t: Uuid, _s: Uuid) -> util::AppResult<Option<Uuid>> {
        Ok(None)
    }
    async fn global_default(&self, _t: Uuid) -> util::AppResult<Option<Uuid>> {
        Ok(Some(Uuid::nil()))
    }
    async fn binding(&self, _t: Uuid, _m: Uuid) -> util::AppResult<llm::ResolvedModel> {
        Ok(llm::ResolvedModel {
            model_id: Uuid::nil(),
            model_key: "mock".into(),
            protocol: llm::ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:9".into(),
            api_key: String::new(),
            context_window: 100_000,
            thinking: llm::ThinkingCapability::Disabled,
            vision: llm::VisionCapability::Disabled,
            max_output: 4096,
        })
    }
}

async fn send_req(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    body: &serde_json::Value,
) -> axum::response::Response {
    let payload = if body.as_object().map(|o| o.is_empty()).unwrap_or(false) {
        String::new()
    } else {
        body.to_string()
    };
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", token)
        .body(Body::from(payload))
        .unwrap_or_else(|e| panic!("构造请求失败: {e}"));
    app.clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot 失败: {e}"))
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

async fn read_sse(resp: axum::response::Response) -> Vec<(String, serde_json::Value)> {
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes).to_string();
    let mut out = Vec::new();
    let mut ev_name = String::new();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            ev_name = name.trim().to_string();
        } else if let Some(data) = line.strip_prefix("data: ") {
            out.push((
                ev_name.clone(),
                serde_json::from_str(data.trim()).unwrap_or_default(),
            ));
        }
    }
    out
}

async fn open_cards(state: &http_api::state::AppState, session: Uuid) -> Vec<serde_json::Value> {
    let rows = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
        .all(state.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查卡片: {e}"));
    rows.into_iter()
        .map(|m| {
            serde_json::json!({
                "requestId": m.id.to_string(),
                "callId": m.function_call_id,
                "tool": m.tool,
                "preview": m.preview,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// ① 挂起 → GET /approvals 出卡 → approve → 卡片消失 → 工具恰执行 1 次 → RunFinished
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_approve_card_roundtrip_executes_tool_once() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 1}))],
        vec![text("approved-and-done")],
    ])
    .await;
    let session = rig.session().await;

    // run1：挂起（Held 帧 + approval_requested）
    let frames = rig.run_sse(session, "执行危险操作").await;
    let names: Vec<&str> = frames.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names.contains(&"approval_requested"),
        "run1 必须下发 approval_requested：{names:?}"
    );
    let held = frames
        .iter()
        .find(|(n, _)| n == "run_interrupted")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("run1 必须有 run_interrupted（Held）：{names:?}"));
    assert_eq!(
        held["reason"].as_str(),
        Some(wire::RUN_HELD_REASON),
        "挂起帧 reason 必须是 legacy 同款稳定标记（前端据此弹卡而非报错）"
    );
    let call_id = frames
        .iter()
        .find(|(n, _)| n == "approval_requested")
        .and_then(|(_, v)| v["functionCallId"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("缺 functionCallId"));
    assert_eq!(rig.danger.load(Ordering::SeqCst), 0, "恢复前工具 0 执行");

    // GET /approvals：native 卡片经窄表投影可见（前端恢复卡数据源）
    let resp = rig
        .send(
            Method::GET,
            &format!("/api/sessions/{session}/approvals"),
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    let items = v["data"]["approvals"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(items.len(), 1, "native 卡片必须出现在审批列表：{items:?}");
    assert_eq!(items[0]["callId"].as_str(), Some(call_id.as_str()));
    assert_eq!(items[0]["tool"].as_str(), Some("danger_step"));
    assert!(
        items[0]["preview"].as_str().is_some_and(|s| !s.is_empty()),
        "卡片 preview 必须非空"
    );
    assert!(
        items[0]["requestId"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "卡片 requestId 必须非空"
    );

    // approve（前端真实形态：路径 runId 为占位 UUID，寻址键是 body.approvalId=callId）
    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": call_id, "approved": true}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "approve 应 200");
    let receipt = body_json(resp).await;
    assert_eq!(
        receipt["code"].as_i64(),
        Some(0),
        "等待项存活时回填必须成功（4101 = 决定面断链回归）：{receipt}"
    );

    // 卡片消失（绝不留幽灵卡）
    assert!(
        open_cards(&rig.state, session).await.is_empty(),
        "approve 后卡片必须从未决集消失"
    );

    // 恢复链（前端 approve 后的空文本 POST /run）→ 工具恰执行 1 次 → RunFinished。
    // 在途（Waiting/Queued/Running）→ 挂流收 run_finished；若恢复 run 已抢先收尾
    // （D-P2-4 竞争窗口）→ 服务端返回空流且**不新建空 run**（不产生空用户轮）。
    let frames2 = rig.run_sse(session, "").await;
    if frames2.is_empty() {
        rig.wait_runs_terminal(session, Duration::from_secs(10))
            .await;
        assert_eq!(
            rig.run_count(session).await,
            1,
            "已收尾空文本不得新建空用户轮 run"
        );
        assert_eq!(
            rig.llm_calls.load(Ordering::SeqCst),
            2,
            "首轮 + 恢复轮恰 2 次模型调用（不得多一轮空消息）"
        );
    } else {
        let names2: Vec<&str> = frames2.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            names2.contains(&"run_finished"),
            "恢复轮必须以 run_finished 收尾：{names2:?}"
        );
        assert!(
            !names2.contains(&"approval_requested"),
            "恢复轮不得二次停靠：{names2:?}"
        );
    }
    assert_eq!(rig.danger.load(Ordering::SeqCst), 1, "获批工具恰执行 1 次");

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ② RBAC / 归属：无写权 403、未知 id 4101 幂等
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_approve_rbac_and_unknown_id_receipt() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 2}))],
        vec![text("done")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;

    let cards = open_cards(&rig.state, session).await;
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    // 未知 id：4101 幂等回执（防枚举探测口径）——HTTP 200 + code 4101
    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": "call-does-not-exist", "approved": true}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "未知 id 恒 200 幂等回执");
    let v = body_json(resp).await;
    assert_eq!(
        v["code"].as_i64(),
        Some(4101),
        "未知 id 必须 4101（不泄露存在性）：{v}"
    );
    assert_eq!(rig.danger.load(Ordering::SeqCst), 0, "4101 不得触发执行");

    // 无写权用户（全新账号、非成员）：403 / 4101 同形（不得放行）
    let stranger = http_api::test_support::sign_access_token(Uuid::now_v7());
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/runs/{}/approve", Uuid::now_v7()))
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {stranger}"))
        .body(Body::from(
            serde_json::json!({"approvalId": call_id, "approved": true}).to_string(),
        ))
        .unwrap_or_else(|e| panic!("req: {e}"));
    let resp = rig
        .app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| panic!("oneshot: {e}"));
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "无凭据/未知用户不得回填"
    );
    assert_eq!(
        rig.danger.load(Ordering::SeqCst),
        0,
        "非授权回填不得触发执行"
    );

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ③ deny：工具 0 执行、run 正常收尾、卡片清理
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_deny_executes_zero_tool_and_run_finishes() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 3}))],
        vec![text("understood-not-running")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;
    let cards = open_cards(&rig.state, session).await;
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": call_id, "approved": false, "note": "不要执行"}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt = body_json(resp).await;
    assert_eq!(
        receipt["code"].as_i64(),
        Some(0),
        "deny 回填必须成功：{receipt}"
    );

    let frames = rig.run_sse(session, "").await;
    if !frames.is_empty() {
        let names: Vec<&str> = frames.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            names.contains(&"run_finished"),
            "deny 后挂流 run 必须正常收尾：{names:?}"
        );
    } else {
        // D-P2-4：恢复 run 已抢先收尾 → 空流且不新建空 run
        rig.wait_runs_terminal(session, Duration::from_secs(10))
            .await;
        assert_eq!(
            rig.run_count(session).await,
            1,
            "已收尾空文本不得新建空 run"
        );
    }
    assert_eq!(rig.danger.load(Ordering::SeqCst), 0, "被拒工具 0 执行");
    assert!(
        open_cards(&rig.state, session).await.is_empty(),
        "deny 后卡片必须清理"
    );

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④ 重复点批准：4101 幂等、不重建 decision
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_repeated_approve_is_idempotent_4101() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 4}))],
        vec![text("done")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;
    let cards = open_cards(&rig.state, session).await;
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();
    let approve_uri = format!("/api/runs/{}/approve", Uuid::now_v7());

    let resp = rig
        .send(
            Method::POST,
            &approve_uri,
            &serde_json::json!({"approvalId": call_id, "approved": true}),
        )
        .await;
    let first = body_json(resp).await;
    assert_eq!(first["code"].as_i64(), Some(0), "首次回填成功：{first}");

    // HTTP 重试 / 双击：4101 幂等丢弃，绝不重建 decision、不重复执行
    for i in 0..3 {
        let resp = rig
            .send(
                Method::POST,
                &approve_uri,
                &serde_json::json!({"approvalId": call_id, "approved": true}),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "重试恒 200");
        let v = body_json(resp).await;
        assert_eq!(
            v["code"].as_i64(),
            Some(4101),
            "第 {i} 次重发必须 4101 幂等：{v}"
        );
    }

    let _ = rig.run_sse(session, "").await;
    assert_eq!(rig.danger.load(Ordering::SeqCst), 1, "工具恰执行 1 次");

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④b D-P2-4 + P2-A2：approve 后空文本 POST /run 在恢复 run 已收尾时——不新建
// 空用户轮 run，且 EOF 前必发一枚合成 RunFinished（订阅竞态 0 帧窗口修复口径）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_empty_text_run_after_resume_completed_creates_no_empty_run() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 9}))],
        vec![text("approved-and-done")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;
    let cards = open_cards(&rig.state, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张卡：{cards:?}");
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": call_id, "approved": true}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt = body_json(resp).await;
    assert_eq!(receipt["code"].as_i64(), Some(0), "approve 成功：{receipt}");

    // 等恢复 run 彻底收尾（工具执行 + 终态落库）
    rig.wait_runs_terminal(session, Duration::from_secs(10))
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while rig.danger.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline, "恢复轮工具执行超时");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let runs_before = rig.run_count(session).await;
    let calls_before = rig.llm_calls.load(Ordering::SeqCst);
    assert_eq!(runs_before, 1, "单条 durable run（原 run 原地恢复）");
    assert_eq!(calls_before, 2, "首轮 + 恢复轮恰 2 次模型调用");

    // 前端 approve 后固定补发的空文本 POST /run：此刻无在途 run、无待消费决定 →
    // 200 SSE 流立即 EOF；绝不 submit 空用户轮新 run / 不调模型 / 不写新轮次。
    // P2-A2（订阅竞态 0 帧窗口修复）：恢复 run 已收尾的会话 EOF 前必发一枚合成
    // RunFinished（最近终态 run 的业务 id）——resume 流恒有终态帧口径。
    let frames = rig.run_sse(session, "").await;
    let terminal_biz = rig
        .stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(rig.queue.clone())
                .session_id(session.to_string())
                .states([RunState::Completed, RunState::Failed, RunState::Cancelled]),
        )
        .await
        .unwrap_or_else(|e| panic!("list terminal runs: {e}"))
        .last()
        .and_then(|r| {
            r.input
                .get("run_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("恢复 run 必已终态落库"));
    assert_eq!(
        frames.len(),
        1,
        "空文本已收尾会话的 resume 流必须恰一枚合成终态帧：{frames:?}"
    );
    assert_eq!(
        frames[0].0, "run_finished",
        "合成终态帧名必须复用既有 wire 变体：{frames:?}"
    );
    assert_eq!(
        frames[0].1["runId"].as_str(),
        Some(terminal_biz.as_str()),
        "合成 RunFinished 的 run_id 必须是最近终态 run 的业务 id：{frames:?} vs {terminal_biz}"
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        rig.run_count(session).await,
        runs_before,
        "空文本已收尾绝不得新建空 run"
    );
    assert_eq!(
        rig.llm_calls.load(Ordering::SeqCst),
        calls_before,
        "不得多调一次模型（模型不得收到空用户消息）"
    );
    assert_eq!(rig.danger.load(Ordering::SeqCst), 1, "工具不得重复执行");

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④b' P2-A2：从无 run 的会话空文本 POST /run 维持空 EOF（合成终态帧窗口外场景）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_empty_text_run_on_fresh_session_stays_empty_eof() {
    let rig = Rig::new(vec![]).await;
    let session = rig.session().await;

    // 从无 run 的会话发空文本 resume 链：无在途 run、无待消费决定、**无任何终态
    // run 行**（合成帧窗口外场景）→ 维持 200 空 SSE 流立即 EOF（P2-A2 前既有
    // 口径不变），且绝不 submit 新 run。
    let frames = rig.run_sse(session, "").await;
    assert!(
        frames.is_empty(),
        "从无 run 的会话空文本 resume 必须维持空 EOF：{frames:?}"
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        rig.run_count(session).await,
        0,
        "空文本 resume 绝不得新建 run 行"
    );

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④c D-P2-3：挂起期 POST /cancel 清卡 + 迟到 approve 显式 4101（非 200/code 0 假成功）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_cancel_parked_run_clears_cards_and_late_approve_is_4101() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 11}))],
        vec![text("never")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;
    let cards = open_cards(&rig.state, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张卡：{cards:?}");
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    // 挂起期取消（与真机 QA 同形：另一节点 POST /api/sessions/{id}/cancel）
    let resp = rig
        .send(
            Method::POST,
            &format!("/api/sessions/{session}/cancel"),
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(
        v["data"]["canceled"].as_bool(),
        Some(true),
        "挂起 run 取消必须生效：{v}"
    );

    // GET /approvals 立即空（无幽灵卡）
    let resp = rig
        .send(
            Method::GET,
            &format!("/api/sessions/{session}/approvals"),
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(
        v["data"]["approvals"].as_array().map(Vec::len),
        Some(0),
        "取消后审批列表必须为空（无幽灵卡）：{v}"
    );

    // 迟到 approve（点已取消的卡）：显式 4101 回执（绝非 200/code 0 空操作）
    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": call_id, "approved": true}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "迟到 approve 恒 200 回执");
    let v = body_json(resp).await;
    assert_eq!(
        v["code"].as_i64(),
        Some(4101),
        "已取消卡的迟到 approve 必须 4101 显式失败/幂等丢弃：{v}"
    );
    assert_eq!(
        rig.danger.load(Ordering::SeqCst),
        0,
        "取消后迟到 approve 不得执行工具"
    );
    assert!(
        open_cards(&rig.state, session).await.is_empty(),
        "迟到 approve 不得复活卡"
    );

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑤ native 运行时缺席形态（测试夹具不注入 rt）：审批链走 legacy 双寻址零变化
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_default_off_keeps_legacy_approval_path() {
    // 不注入 native 运行时（夹具形态；P4 起生产装配恒有 native rt——本测试锁定
    // 的是分流判据的 None 臂：审批端点走 legacy 双寻址路径，未知 id 恒 4101、
    // 不触发任何 native 侧动作。遗留 legacy 卡的 REST 收敛能力在 P4 退役 legacy
    // 执行面后仍然保留——见 run.rs approve 双寻址路径）。
    let org = http_api::test_support::minimal_org().await;
    let app = http_api::build_router(org.state.clone());
    let token = format!(
        "Bearer {}",
        http_api::test_support::sign_access_token(org.user)
    );
    let resp = send_req(
        &app,
        Method::POST,
        &format!("/api/runs/{}/approve", Uuid::now_v7()),
        &token,
        &serde_json::json!({"approvalId": "call-legacy-none", "approved": true}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "legacy 分流恒 200 幂等回执");
    let v = body_json(resp).await;
    assert_eq!(
        v["code"].as_i64(),
        Some(4101),
        "默认关时审批链行为与 main 一致（未知 id 4101）：{v}"
    );
    org.state.db.close().await;
}

// ---------------------------------------------------------------------------
// ⑥ P3 R2-1 / R2-2a：执行节点宽视图幽灵卡——对账收口 + 迟到 approve/ask 全拓扑 4101
//
// 复现 QA 拓扑：执行节点 wrapper 经 `hold_or_take_decision → submit_inbox` 在本节点
// 内存宽视图登记停靠卡；跨节点批准（另一 gate/控制面只写共享窄表 + 框架面 + wake）
// 后恢复轮 governed 消费（不触碰执行节点宽视图）→ 执行节点残留幽灵卡。
// ---------------------------------------------------------------------------

/// 在指定 gate（「节点」的内存宽视图）登记停靠卡——等价 QA 拓扑中执行节点
/// wrapper 的 `submit_inbox`（用挂起卡的同一 scope + 框架 pending 行携带的原始请求）。
async fn seed_wide_view_on(rig: &Rig, gate: &Arc<approval::ApprovalGateImpl>, session: Uuid) {
    gate.init_approval_service(None)
        .unwrap_or_else(|e| panic!("init service: {e}"));
    let scope = adk_core::ApprovalScope::new(
        rig.tenant.to_string(),
        rig.owner.to_string(),
        session.to_string(),
    );
    let pending = rig
        .stores
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert!(!pending.is_empty(), "框架面挂起在册");
    let service = gate.approval_service().unwrap_or_else(|| panic!("service"));
    for entry in &pending {
        service
            .submit_call(adk_core::ApprovalCall {
                scope: scope.clone(),
                request: entry.request.clone(),
                reason: "P3 ghost topology seed".into(),
                agent_name: "root".into(),
                invocation_id: "inv-p3-ghost".into(),
                run_id: None,
                acting: None,
            })
            .await
            .unwrap_or_else(|e| panic!("submit_call: {e}"));
    }
}

/// 跨节点批准：另一 gate 实例 + 共享 stores 的控制面直调 `approve_by_call`
/// （只经共享窄表 CAS + 框架 decide + wake——绝不触碰执行节点内存宽视图）。
async fn cross_node_approve(rig: &Rig, session: Uuid, call_id: &str) -> bool {
    let gate_b: Arc<approval::ApprovalGateImpl> =
        Arc::new(approval::ApprovalGateImpl::new(rig.state.db.clone()));
    let empty_toolset: Arc<dyn adk_core::Toolset> =
        Arc::new(tools::ToolRegistry::new().with_name("cross-node-tools"));
    let deps = Arc::new(AgentDeps {
        db: rig.state.db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(
            rig.state.db.clone(),
            rig.state
                .test_storage
                .clone()
                .unwrap_or_else(|| panic!("storage")),
        )),
        sessions: Arc::new(session::DbSessionService::new(
            rig.state.db.clone(),
            transcript::TranscriptStore::new(
                rig.state.db.clone(),
                rig.state
                    .test_storage
                    .clone()
                    .unwrap_or_else(|| panic!("storage")),
            ),
        )),
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(MockSource))),
        tools: Arc::new(StaticToolset::new(empty_toolset)),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util::redact::Redactor::new(),
        )),
        approvals: Some(gate_b as Arc<dyn tools::ApprovalStore>),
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
    let slice = Arc::new(SliceRunStore::new(rig.stores.inner_runs.clone()));
    let control = NativeControlPlane::new(
        NativeKernelConfig {
            queue: rig.queue.clone(),
            ..NativeKernelConfig::default()
        },
        deps,
        slice,
        rig.stores.clone(),
        Arc::new(FrameBus(rig.state.bus.clone())),
    );
    control
        .approve_by_call(
            rig.tenant,
            rig.owner,
            session,
            call_id,
            &tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("cross approve: {e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_ghost_card_reconciled_and_late_approve_ask_are_4101() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 21}))],
        vec![text("approved-then-done")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "执行危险操作").await;
    let cards = open_cards(&rig.state, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张卡");
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    // 执行节点宽视图登记（wrapper submit_inbox 等价物，登记在 rig 自有 gate）。
    let rig_gate = rig
        .state
        .approval
        .clone()
        .unwrap_or_else(|| panic!("approval"));
    seed_wide_view_on(&rig, &rig_gate, session).await;

    // 跨节点批准 + 恢复轮收尾（governed 消费不触碰执行节点宽视图 → 幽灵卡）。
    assert!(
        cross_node_approve(&rig, session, &call_id).await,
        "跨节点批准成功"
    );
    rig.wait_runs_terminal(session, Duration::from_secs(15))
        .await;
    assert_eq!(rig.danger.load(Ordering::SeqCst), 1, "工具恰执行 1 次");

    // R2-2a：幽灵卡迟到 approve——新代码 4101（旧代码回落 legacy 宽路径 200/code 0
    // 假成功：decide_native 在执行节点宽视图 open 请求上成功）。
    let resp = rig
        .send(
            Method::POST,
            &format!("/api/runs/{}/approve", Uuid::now_v7()),
            &serde_json::json!({"approvalId": call_id, "approved": true}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(
        v["code"].as_i64(),
        Some(4101),
        "执行节点幽灵卡 approve 必须 4101（旧代码 200 假成功）：{v}"
    );
    assert_eq!(
        rig.danger.load(Ordering::SeqCst),
        1,
        "幽灵卡 approve 零副作用"
    );

    // R2-2a ask 臂：幽灵卡 ask-answer 同样 4101（旧代码 decide_native Respond 200）。
    let resp = rig
        .send(
            Method::POST,
            "/api/ask-answer",
            &serde_json::json!({"approvalId": call_id, "answer": "late-answer"}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(
        v["code"].as_i64(),
        Some(4101),
        "执行节点幽灵卡 ask-answer 必须 4101：{v}"
    );

    // R2-1：GET /approvals 查询时点对账——幽灵卡在本响应即消失（三节点视图一致；
    // 旧代码此处持续返回 1 张幽灵卡 ≥70s 直至重启）。
    let resp = rig
        .send(
            Method::GET,
            &format!("/api/sessions/{session}/approvals"),
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(
        v["data"]["approvals"].as_array().map(Vec::len),
        Some(0),
        "跨节点已决后执行节点 GET /approvals 不再出幽灵卡：{v}"
    );
    assert!(
        open_cards(&rig.state, session).await.is_empty(),
        "窄表无残留未决卡"
    );

    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑦ P3 R2-2b：3 路并发 approve 恰 1×200/code 0、其余 4101（副作用严格单次）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_native_concurrent_approve_yields_exactly_one_success() {
    let rig = Rig::new(vec![
        vec![fn_call("danger_step", serde_json::json!({"step": 31}))],
        vec![text("concurrent-final")],
    ])
    .await;
    let session = rig.session().await;
    let _ = rig.run_sse(session, "并发批准").await;
    let cards = open_cards(&rig.state, session).await;
    assert_eq!(cards.len(), 1, "挂起 1 张卡");
    let call_id = cards[0]["callId"].as_str().unwrap_or_default().to_string();

    // 3 路并发 approve 同卡（barrier 同发；WSL 三节点真机由 QA 复测覆盖 2×200 旧象）。
    // 契约：恰 1×200/code 0、其余 4101；副作用（工具执行/决定落库）严格单次。
    let send = |rig: &Rig, cid: String| {
        let app = rig.app.clone();
        let token = rig.token.clone();
        let uri = format!("/api/runs/{}/approve", Uuid::now_v7());
        let body = serde_json::json!({"approvalId": cid, "approved": true}).to_string();
        async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header("content-type", "application/json")
                .header("authorization", token)
                .body(Body::from(body))
                .unwrap_or_else(|e| panic!("req: {e}"));
            app.oneshot(req)
                .await
                .unwrap_or_else(|e| panic!("oneshot: {e}"))
        }
    };
    let (r1, r2, r3) = tokio::join!(
        send(&rig, call_id.clone()),
        send(&rig, call_id.clone()),
        send(&rig, call_id.clone()),
    );
    let mut zero = 0usize;
    let mut gone = 0usize;
    for r in [r1, r2, r3] {
        assert_eq!(r.status(), StatusCode::OK);
        let v = body_json(r).await;
        match v["code"].as_i64() {
            None | Some(0) => zero += 1,
            Some(4101) => gone += 1,
            other => panic!("并发 approve 响应契约外码：{other:?} {v}"),
        }
    }
    assert_eq!(zero, 1, "并发 approve 恰 1×200/code 0");
    assert_eq!(gone, 2, "其余并发请求 4101 幂等回执");

    // 副作用严格单次 + 收尾闭环。
    rig.wait_runs_terminal(session, Duration::from_secs(15))
        .await;
    assert_eq!(rig.danger.load(Ordering::SeqCst), 1, "工具恰执行 1 次");
    assert!(
        open_cards(&rig.state, session).await.is_empty(),
        "卡片清空无残留"
    );

    rig.cleanup().await;
}
