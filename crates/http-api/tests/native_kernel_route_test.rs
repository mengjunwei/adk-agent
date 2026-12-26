//! P1 HTTP 跨实例原生多节点路由集成测试（`cluster` feature：真实 `sse_routing_mw` 与完整中间件链）。
//! 节点 A 跑原生 worker 执行；节点 B 无 worker（纯控制面/API 接入）——两实例共享 SQLite 会话库、
//! 原生 run SQLite 库（各自独立连接池）与同一 `MemoryPubSub` broker（各自独立 `EventBus` 实例），
//! 各自独立本机 `RunRegistry`。验证原生路由跨实例全链无 307、SSE 终态干净收尾；legacy 仍按原 307。

#![cfg(feature = "cluster")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, RunState};
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeKernelConfig, NativeModelProvider,
    NativeModelSpec, NativeRuntime, NativeStores, NativeWorker, SessionFrameBus, SliceRunStore,
};
use agent::{AgentDeps, StaticToolset};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_api::routing::ClusterRouter;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use tower::ServiceExt;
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

struct TestView {
    nodes: Vec<cluster::NodeView>,
}
impl TestView {
    fn new(raw: Vec<(String, String, u64)>) -> Self {
        Self {
            nodes: raw
                .into_iter()
                .map(|(addr, uuid, sessions)| cluster::NodeView {
                    node_id: addr.clone(),
                    uuid,
                    addr,
                    state: "Alive".into(),
                    heartbeat: 1,
                    load: HashMap::from([("sessions".to_string(), sessions.to_string())]),
                })
                .collect(),
        }
    }
}
#[async_trait::async_trait]
impl cluster::MembershipView for TestView {
    async fn live_nodes(&self) -> Vec<cluster::NodeView> {
        self.nodes.clone()
    }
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
            provider_digest: format!("model-name-{}", self.0.name()),
        })
    }
}

struct KProvider;
impl util_crypto::KeyProvider for KProvider {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

fn deps_for(
    db: db_core::Database,
    dir: &std::path::Path,
    toolset_src: Arc<dyn agent::ToolsetSource>,
) -> Arc<AgentDeps> {
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: dir.join("obj").display().to_string(),
        bucket: String::new(),
    };
    let s1 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("s1: {e}"));
    let s2 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("s2: {e}"));
    let source = llm::DbModelSource::new(db.clone(), Arc::new(KProvider));
    Arc::new(AgentDeps {
        transcript: Arc::new(transcript::TranscriptStore::new(db.clone(), s1)),
        sessions: Arc::new(session_store::DbSessionService::new(
            db.clone(),
            transcript::TranscriptStore::new(db.clone(), s2),
        )),
        db,
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(source))),
        tools: toolset_src,
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util_redact::Redactor::new(),
        )),
        approvals: None,
        leases: Arc::new(agent::StoreSessionLease::new(Arc::new(
            adk_core::InMemoryLeaseStore::new(),
        ))),
        native_cross_guard: None,
        approval_timeout: Duration::from_secs(30),
        lease_ttl: Duration::from_secs(600),
        window_slot: None,
        board: None,
        subagent: Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        attended_runs: None,
        audit: None,
    })
}

struct HttpRig {
    app_a: axum::Router,
    app_b: axum::Router,
    st_a: http_api::state::AppState,
    st_b: http_api::state::AppState,
    token: String,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
    worker_a: Arc<NativeWorker>,
    stores_a: Arc<NativeStores>,
    stores_b: Arc<NativeStores>,
    dir: PathBuf,
    queue: String,
    gate: Arc<NativeAdmissionGate>,
}

impl HttpRig {
    async fn new(model: Arc<dyn Llm>, tool_items: Vec<Arc<dyn adk_core::Tool>>) -> Self {
        let (mut st_a, mut st_b, tenant, team, owner) =
            http_api::test_support::minimal_pair_on_shared_bus().await;
        let dir = std::env::temp_dir().join(format!("adk-http-native-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let run_url = format!(
            "sqlite://{}?mode=rwc",
            dir.join("native-runs.db")
                .display()
                .to_string()
                .replace('\\', "/")
        );
        let stores_a = Arc::new(
            NativeStores::connect_sqlite(&run_url)
                .await
                .unwrap_or_else(|e| panic!("stores_a: {e}")),
        );
        let stores_b = Arc::new(
            NativeStores::connect_sqlite(&run_url)
                .await
                .unwrap_or_else(|e| panic!("stores_b: {e}")),
        );
        let queue = format!("attended-native-httptest-{}", Uuid::now_v7().simple());
        let cfg = NativeKernelConfig {
            enabled: true,
            rollout_percent: 100,
            queue: queue.clone(),
            lease_ttl: Duration::from_secs(6),
            poll_interval: Duration::from_millis(25),
            max_concurrent_runs: 4,
            max_attempts: 3,
            run_timeout: Duration::from_secs(30),
            ..NativeKernelConfig::default()
        };
        let mut reg = tools::ToolRegistry::new().with_name("http-native-tools");
        for t in tool_items {
            reg.register(t);
        }
        let toolset: Arc<dyn adk_core::Toolset> = Arc::new(reg);
        let tools_src: Arc<dyn agent::ToolsetSource> = Arc::new(StaticToolset::new(toolset));
        let deps_a = deps_for(st_a.db.clone(), &dir, tools_src.clone());
        let deps_b = deps_for(st_b.db.clone(), &dir, tools_src);

        let gate = Arc::new(
            NativeAdmissionGate::new(&cfg, st_a.db.clone(), stores_a.inner_runs.clone())
                .with_steer_store(stores_a.steer.clone()),
        );
        let slice_a = Arc::new(SliceRunStore::new(stores_a.inner_runs.clone()));
        let slice_b = Arc::new(SliceRunStore::new(stores_b.inner_runs.clone()));
        let exec_a = Arc::new(agent::native_kernel::NativeExecutor::new(
            cfg.clone(),
            deps_a.clone(),
            Arc::new(FixedModelProvider(model)),
            stores_a.clone(),
            slice_a.clone(),
            Arc::new(FrameBus(st_a.bus.clone())),
        ));
        let worker_a = Arc::new(NativeWorker::spawn(&exec_a));

        let control_a = Arc::new(
            NativeControlPlane::new(
                cfg.clone(),
                deps_a,
                slice_a.clone(),
                stores_a.clone(),
                Arc::new(FrameBus(st_a.bus.clone())),
            )
            .with_local_worker(&worker_a)
            .with_admission_gate(gate.clone()),
        );
        let control_b = Arc::new(
            NativeControlPlane::new(
                cfg.clone(),
                deps_b,
                slice_b.clone(),
                stores_b.clone(),
                Arc::new(FrameBus(st_b.bus.clone())),
            )
            .with_admission_gate(gate.clone()),
        );
        let rt_a = Arc::new(NativeRuntime {
            control: control_a,
            gate: gate.clone(),
            worker: Some(worker_a.clone()),
            slice_runs: slice_a,
        });
        let rt_b = Arc::new(NativeRuntime {
            control: control_b,
            gate: gate.clone(),
            worker: None, // B 无 worker（纯控制面接入）
            slice_runs: slice_b,
        });
        assert!(st_a.inject_native_kernel(rt_a));
        assert!(st_b.inject_native_kernel(rt_b));

        let remote_uuid = "01940000-0000-7000-8000-000000000099";
        let remote_addr = "http://10.0.0.99:8080";
        let make_cluster_router =
            |st: &http_api::state::AppState, self_addr: &str, self_id: Uuid| {
                let view = Arc::new(TestView::new(vec![(
                    remote_addr.to_string(),
                    remote_uuid.to_string(),
                    0,
                )]));
                let lease =
                    agent::StoreSessionLease::new(Arc::new(adk_core::InMemoryLeaseStore::new()));
                let sr = Arc::new(cluster::SessionRouter::new(
                    Arc::new(st.db.clone()),
                    view as Arc<dyn cluster::MembershipView>,
                    lease,
                    Arc::new(st.transcript.clone()),
                    self_addr.to_string(),
                    self_id,
                ));
                Arc::new(ClusterRouter {
                    router: sr,
                    self_node: self_addr.to_string(),
                    self_node_uuid: self_id,
                    probe: kv_redis::test_support::static_probe(true),
                    auth: st.auth.clone(),
                    db: st.db.clone(),
                    native_gate: Some(
                        gate.clone() as Arc<dyn agent::native_kernel::NativeRoutePredicate>
                    ),
                })
            };
        let id_a = Uuid::now_v7();
        let id_b = Uuid::now_v7();
        let cr_a = make_cluster_router(&st_a, "http://10.0.0.2:8080", id_a);
        let cr_b = make_cluster_router(&st_b, "http://10.0.0.3:8080", id_b);
        let app_a = http_api::build_router_with_cluster(st_a.clone(), cr_a);
        let app_b = http_api::build_router_with_cluster(st_b.clone(), cr_b);
        let token = format!(
            "Bearer {}",
            http_api::test_support::sign_access_token(owner)
        );
        Self {
            app_a,
            app_b,
            st_a,
            st_b,
            token,
            tenant,
            team,
            owner,
            worker_a,
            stores_a,
            stores_b,
            dir,
            queue,
            gate,
        }
    }

    async fn session(&self, native_auto: bool) -> Uuid {
        let project = db_entities::fixtures::seed_project(
            self.st_a.db.conn(),
            self.tenant,
            self.team,
            self.owner,
        )
        .await;
        let provider = db_entities::fixtures::seed_provider(
            self.st_a.db.conn(),
            self.tenant,
            self.team,
            self.owner,
        )
        .await;
        let resp = self
            .send(
                &self.app_b,
                Method::POST,
                &format!("/api/teams/{}/sessions", self.team),
                &serde_json::json!({"title":"native-http","projectId":project,"providerId":provider}),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "建会话 200");
        let v = body_json(resp).await;
        let sid = Uuid::parse_str(v["data"]["id"].as_str().unwrap_or_default())
            .unwrap_or_else(|e| panic!("session id uuid: {e}"));
        if native_auto {
            let mut m: db_entities::sessions::ActiveModel =
                db_entities::sessions::Entity::find_by_id(sid)
                    .one(self.st_a.db.conn())
                    .await
                    .unwrap_or_else(|e| panic!("q session: {e}"))
                    .unwrap_or_else(|| panic!("session row"))
                    .into();
            m.settings = Set(Some(serde_json::json!({"approvalPolicy": "auto_approve"})));
            m.update(self.st_a.db.conn())
                .await
                .unwrap_or_else(|e| panic!("upd settings: {e}"));
        }
        sid
    }

    async fn send(
        &self,
        app: &axum::Router,
        method: Method,
        uri: &str,
        body: &serde_json::Value,
    ) -> axum::response::Response {
        send_req(app, method, uri, &self.token, body).await
    }

    async fn run_sse_post(
        app: &axum::Router,
        session: Uuid,
        token: &str,
        text: &str,
    ) -> axum::response::Response {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/sessions/{session}/run"))
            .header("content-type", "application/json")
            .header("authorization", token)
            .body(Body::from(
                serde_json::json!({"messages":[{"role":"user","text":text}]}).to_string(),
            ))
            .unwrap_or_else(|e| panic!("req: {e}"));
        app.clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| panic!("oneshot run: {e}"))
    }

    async fn run_row(&self, session: Uuid) -> Vec<adk_core::RunRecord> {
        self.stores_a
            .inner_runs
            .list(
                adk_core::RunFilter::default()
                    .queue(self.queue.clone())
                    .session_id(session.to_string()),
            )
            .await
            .unwrap_or_else(|e| panic!("list runs: {e}"))
    }

    async fn assignments_count(&self, session: Uuid) -> u64 {
        db_entities::session_assignments::Entity::find()
            .filter(db_entities::session_assignments::Column::SessionId.eq(session))
            .all(self.st_a.db.conn())
            .await
            .map(|v| v.len() as u64)
            .unwrap_or(0)
    }

    async fn cleanup(self) {
        let Self {
            worker_a,
            stores_a,
            stores_b,
            st_a,
            st_b,
            app_a,
            app_b,
            dir,
            ..
        } = self;
        worker_a.shutdown(Duration::from_secs(10)).await;
        drop(app_a);
        drop(app_b);
        st_a.db.close().await;
        st_b.db.close().await;
        if let Some(p) = stores_a.steer.sqlite_pool() {
            p.close().await;
        }
        if let Some(p) = stores_b.steer.sqlite_pool() {
            p.close().await;
        }
        drop(st_a);
        drop(st_b);
        drop(stores_a);
        drop(stores_b);
        drop(worker_a);
        for _ in 0..40 {
            if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

fn send_req<'a>(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &'a str,
    body: &serde_json::Value,
) -> futures::future::BoxFuture<'a, axum::response::Response> {
    // 不借用局部 uri：直接构建 owned Request 立即发 oneshot 返回 future
    let b = Request::builder()
        .method(method)
        .uri(uri.to_string())
        .header("content-type", "application/json")
        .header("authorization", token.to_string());
    let bs = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let req = b
        .body(Body::from(bs))
        .unwrap_or_else(|e| panic!("req build: {e}"));
    let app_c = app.clone();
    Box::pin(async move {
        app_c
            .oneshot(req)
            .await
            .unwrap_or_else(|e| panic!("oneshot: {e}"))
    })
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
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

// ---------------------------------------------------------------------------
// 测试 1：POST /run 打 B、执行在 A、run_status 查 A 和 B、run/stream 重挂另一节点，全程无 307
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_cross_instance_run_sse_status_and_stream_restore_no_307() {
    let mock = Arc::new(
        llm::test_support::MockLlm::new(
            "http-stream",
            vec![vec![
                partial("chunk-A "),
                partial("chunk-B "),
                partial("chunk-C"),
                final_t("end"),
            ]],
        )
        .with_chunk_delay(Duration::from_millis(150)),
    );
    let rig = HttpRig::new(mock, Vec::new()).await;
    let sid = rig.session(true).await;

    let app_b = rig.app_b.clone();
    let tok = rig.token.clone();
    let post_handle = tokio::spawn(async move {
        let resp = HttpRig::run_sse_post(&app_b, sid, &tok, "跨节点问题").await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "native POST /run 在 B 节点必须 200 而非 307"
        );
        tokio::time::timeout(Duration::from_secs(15), read_sse_frames(resp))
            .await
            .unwrap_or_else(|_| panic!("POST SSE 流在终态后必须干净 EOF 不挂死"))
    });

    // 等 native run Running
    let mut running_seen = false;
    for _ in 0..80 {
        let st_b = rig
            .send(
                &rig.app_b,
                Method::GET,
                &format!("/api/sessions/{sid}/run"),
                &serde_json::Value::Null,
            )
            .await;
        assert_eq!(st_b.status(), StatusCode::OK, "run_status 在 B 不 307");
        let j = body_json(st_b).await;
        if j["data"]["running"] == serde_json::json!(true) {
            running_seen = true;
            let rid = j["data"]["runId"].as_str().unwrap_or_default().to_string();
            assert!(!rid.is_empty(), "run_status 返回正确 runId");
            // 另一个实例 A 也查到 running:true
            let st_a = rig
                .send(
                    &rig.app_a,
                    Method::GET,
                    &format!("/api/sessions/{sid}/run"),
                    &serde_json::Value::Null,
                )
                .await;
            assert_eq!(st_a.status(), StatusCode::OK, "run_status 在 A 不 307");
            let ja = body_json(st_a).await;
            assert_eq!(ja["data"]["running"], serde_json::json!(true));
            assert_eq!(ja["data"]["runId"].as_str().unwrap_or_default(), rid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(running_seen, "在窗口内观测到跨实例 running:true");

    // 刷新重挂订阅打到节点 A 的 `GET /run/stream`（非执行发起节点 B、无本地 RunRegistry）
    let rs_resp = rig
        .send(
            &rig.app_a,
            Method::GET,
            &format!("/api/sessions/{sid}/run/stream"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(
        rs_resp.status(),
        StatusCode::OK,
        "run/stream 在远端实例 A 200 非 307"
    );
    let rs_frames = tokio::time::timeout(Duration::from_secs(10), read_sse_frames(rs_resp))
        .await
        .unwrap_or_else(|_| panic!("run/stream 终态后干净 EOF"));

    let post_frames = post_handle
        .await
        .unwrap_or_else(|e| panic!("post join: {e}"));
    let terms_post: Vec<_> = post_frames
        .iter()
        .filter(|(n, _)| matches!(n.as_str(), "run_finished" | "run_error" | "run_interrupted"))
        .collect();
    assert_eq!(terms_post.len(), 1, "POST SSE 终态帧恰 1：{post_frames:?}");
    assert_eq!(
        terms_post[0].0, "run_finished",
        "正常完成终态 run_finished：{post_frames:?}"
    );
    let deltas: usize = post_frames
        .iter()
        .filter(|(n, _)| n == "text_delta")
        .count();
    assert!(deltas >= 3, "实时增量帧齐全（>=3），实际 {deltas}");

    // run/stream 若抓到最后帧也应干净关闭；不断言具体帧数（取决于重挂时刻），但不得含 run_error。
    assert!(
        rs_frames.iter().all(|(n, _)| n != "run_error"),
        "恢复订阅无错误帧：{rs_frames:?}"
    );

    // 结束后两侧 run_status running:false
    for app in [&rig.app_a, &rig.app_b] {
        let st = rig
            .send(
                app,
                Method::GET,
                &format!("/api/sessions/{sid}/run"),
                &serde_json::Value::Null,
            )
            .await;
        assert_eq!(st.status(), StatusCode::OK);
        assert_eq!(
            body_json(st).await["data"]["running"],
            serde_json::json!(false)
        );
    }
    assert_eq!(
        rig.assignments_count(sid).await,
        0,
        "native 会话全程未写 session_assignments（未走 sticky/307）"
    );
    assert!(
        rig.run_row(sid)
            .await
            .iter()
            .any(|r| r.state == RunState::Completed)
    );
    rig.cleanup().await;
}

fn partial(t: &str) -> adk_core::LlmResponse {
    let mut r = adk_core::LlmResponse::new(adk_core::Content::new("model").with_text(t));
    r.partial = true;
    r.turn_complete = false;
    r
}
fn final_t(t: &str) -> adk_core::LlmResponse {
    let mut r = adk_core::LlmResponse::new(adk_core::Content::new("model").with_text(t));
    r.turn_complete = true;
    r
}

// ---------------------------------------------------------------------------
// 测试 2：跨实例 steer（B 写共享箱，A 消费）与跨实例 cancel（B request_cancel，A 收口）
// ---------------------------------------------------------------------------

struct DelayTool {
    delay: Duration,
    started: Arc<std::sync::atomic::AtomicBool>,
}
impl std::fmt::Debug for DelayTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelayTool").finish()
    }
}
#[async_trait::async_trait]
impl adk_core::Tool for DelayTool {
    fn name(&self) -> &str {
        "http_delay_tool"
    }
    fn description(&self) -> &str {
        "延时工具"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Ok(serde_json::json!({"ok": true, "args": args}))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_cross_instance_steer_and_cancel_no_307() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut fc = adk_core::LlmResponse::new(adk_core::Content {
        role: "model".into(),
        parts: vec![adk_core::Part::FunctionCall {
            name: "http_delay_tool".into(),
            args: serde_json::json!({"v": 1}),
            id: Some("call-delay-1".into()),
            thought_signature: None,
        }],
    });
    fc.turn_complete = false;
    let llm = Arc::new(llm::test_support::MockLlm::new(
        "http-steer-model",
        vec![vec![fc], vec![final_t("steered-finished")]],
    ));
    let rig = HttpRig::new(
        llm.clone(),
        vec![Arc::new(DelayTool {
            delay: Duration::from_millis(700),
            started: started.clone(),
        })],
    )
    .await;
    let sid = rig.session(true).await;

    let app_b_post = rig.app_b.clone();
    let tok_post = rig.token.clone();
    let post_task = tokio::spawn(async move {
        let resp = HttpRig::run_sse_post(&app_b_post, sid, &tok_post, "做慢工具").await;
        assert_eq!(resp.status(), StatusCode::OK);
        read_sse_frames(resp).await
    });

    while !started.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // B 节点发 steer（B 本地无 Runner）→ HTTP 200 + steerId；跨节点经共享箱注入 A 的 Runner。
    let steer_resp = rig
        .send(
            &rig.app_b,
            Method::POST,
            &format!("/api/sessions/{sid}/steer"),
            &serde_json::json!({"content":"HTTP-STEER-PAYLOAD-1"}),
        )
        .await;
    assert_eq!(
        steer_resp.status(),
        StatusCode::OK,
        "native steer 在 B 节点 200 非 307"
    );
    let sj = body_json(steer_resp).await;
    assert!(
        sj["data"]["steerId"].as_str().unwrap_or_default().len() > 10,
        "steer 回执含 steerId：{sj}"
    );

    let post_frames = tokio::time::timeout(Duration::from_secs(15), post_task)
        .await
        .unwrap_or_else(|_| panic!("steer run 终态关流超时"))
        .unwrap_or_else(|e| panic!("post join: {e}"));
    assert!(
        post_frames.iter().any(|(n, _)| n == "run_finished"),
        "steer 后正常完成：{post_frames:?}"
    );
    let reqs = llm.recorded();
    assert!(reqs.len() >= 2);
    let t2: String = reqs[1]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            adk_core::Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        t2.contains("HTTP-STEER-PAYLOAD-1"),
        "模型下一轮请求收到跨节点 HTTP steer：{t2}"
    );

    // 取消用独立慢流会话（同一 rig 的模型已换——另起慢流 rig 聚焦 cancel）
    rig.cleanup().await;

    #[derive(Debug)]
    struct SlowCancelLlm;
    #[async_trait::async_trait]
    impl Llm for SlowCancelLlm {
        fn name(&self) -> &str {
            "slow-cancel"
        }
        async fn generate_content(
            &self,
            _r: adk_core::LlmRequest,
            _s: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::unfold(0u32, |i| async move {
                if i >= 60 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                Some((Ok(partial(&format!("s{i}"))), i + 1))
            })))
        }
    }
    let rig2 = HttpRig::new(Arc::new(SlowCancelLlm), Vec::new()).await;
    let sid2 = rig2.session(true).await;
    let app_a_post = rig2.app_a.clone();
    let tok2 = rig2.token.clone();
    let post_c = tokio::spawn(async move {
        let resp = HttpRig::run_sse_post(&app_a_post, sid2, &tok2, "长流式").await;
        assert_eq!(resp.status(), StatusCode::OK);
        read_sse_frames(resp).await
    });
    let mut active = false;
    for _ in 0..60 {
        let st = rig2
            .send(
                &rig2.app_b,
                Method::GET,
                &format!("/api/sessions/{sid2}/run"),
                &serde_json::Value::Null,
            )
            .await;
        if body_json(st).await["data"]["running"] == serde_json::json!(true) {
            active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(active);
    let c1 = rig2
        .send(
            &rig2.app_b,
            Method::POST,
            &format!("/api/sessions/{sid2}/cancel"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(c1.status(), StatusCode::OK, "跨节点 cancel 在 B 200 非 307");
    assert_eq!(
        body_json(c1).await["data"]["canceled"],
        serde_json::json!(true)
    );
    let frames_c = match tokio::time::timeout(Duration::from_secs(10), post_c).await {
        Ok(r) => r.unwrap_or_else(|e| panic!("join c: {e}")),
        Err(_) => {
            let rows = rig2.run_row(sid2).await;
            let info: Vec<String> = rows
                .iter()
                .map(|r| {
                    format!(
                        "state={:?} attempt={} cancel_req={} lease_owner={:?} err={:?} result={:?}",
                        r.state, r.attempt, r.cancel_requested, r.lease_owner, r.error, r.result
                    )
                })
                .collect();
            panic!("cancel 后 SSE 未及时 EOF；durable rows={info:?}");
        }
    };
    let terms: Vec<_> = frames_c
        .iter()
        .filter(|(n, _)| matches!(n.as_str(), "run_finished" | "run_error" | "run_interrupted"))
        .collect();
    assert_eq!(terms.len(), 1, "cancel 唯一终态帧：{frames_c:?}");
    assert_eq!(
        terms[0].0, "run_interrupted",
        "cancel 终态为 RunInterrupted"
    );
    {
        let rows = rig2.run_row(sid2).await;
        let info: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "id={} state={:?} attempt={} epoch={} cancel_req={} err={:?}",
                    r.run_id, r.state, r.attempt, r.lease_epoch, r.cancel_requested, r.error
                )
            })
            .collect();
        assert!(
            rows.iter().any(|r| r.state == RunState::Cancelled),
            "cancel 测试行无 Cancelled：{info:?}; frames_c={frames_c:?}"
        );
    }
    // 重复 cancel 幂等 HTTP 200 成功回执不报错不 307。
    let c2 = rig2
        .send(
            &rig2.app_b,
            Method::POST,
            &format!("/api/sessions/{sid2}/cancel"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(c2.status(), StatusCode::OK);
    assert_eq!(rig2.assignments_count(sid2).await, 0);
    rig2.cleanup().await;
}

// ---------------------------------------------------------------------------
// 测试 3：同一 `sse_routing_mw` 下 native 四路径放行 200、legacy 会话照旧 307
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn middleware_native_paths_bypass_307_while_legacy_session_still_redirects() {
    let rig = HttpRig::new(
        Arc::new(llm::test_support::MockLlm::new("idle", vec![])),
        Vec::new(),
    )
    .await;
    let s_nat = rig.session(true).await;
    // P2 语义变更：`ask_when_needed`（默认策略）已准入 native（审批挂起生产化），
    // 故「legacy 会话」不再由策略档区分，改由灰度面制造——`rollout=0` + 仅白名单
    // `s_nat` 命中，`s_leg` 不在白名单即留 legacy（对外默认开关/比例零变化的同一套谓词）。
    rig.gate.set_whitelist(vec![s_nat]);
    rig.gate.set_rollout_percent(0);
    let s_leg = rig.session(false).await; // 默认 settings，但不在白名单 → legacy

    // native 四条路径：/run (GET run_status)、/run/stream、/steer、/cancel 全部直接本机处理非 307。
    let r1 = rig
        .send(
            &rig.app_b,
            Method::GET,
            &format!("/api/sessions/{s_nat}/run"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(
        r1.status(),
        StatusCode::OK,
        "native GET run_status 200 非 307"
    );
    let r2 = rig
        .send(
            &rig.app_b,
            Method::POST,
            &format!("/api/sessions/{s_nat}/cancel"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(r2.status(), StatusCode::OK, "native cancel 200 非 307");
    let r3 = rig
        .send(
            &rig.app_b,
            Method::POST,
            &format!("/api/sessions/{s_nat}/steer"),
            &serde_json::json!({"content":"x"}),
        )
        .await;
    assert_eq!(
        r3.status(),
        StatusCode::OK,
        "native steer 200 非 307（4101 业务回执也是 200 信封而非 307）"
    );
    let r4 = rig
        .send(
            &rig.app_b,
            Method::GET,
            &format!("/api/sessions/{s_nat}/run/stream"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(r4.status(), StatusCode::OK, "native run/stream 200 非 307");

    // legacy 会话在同一路由器中间件上仍走原 decide → 307 到远端 FakeView 节点，Location 含完整路径。
    let l1 = rig
        .send(
            &rig.app_b,
            Method::POST,
            &format!("/api/sessions/{s_leg}/run"),
            &serde_json::json!({"messages":[{"role":"user","text":"hi"}]}),
        )
        .await;
    assert_eq!(
        l1.status(),
        StatusCode::TEMPORARY_REDIRECT,
        "legacy 会话必须照旧 307：{}",
        l1.status()
    );
    let loc = l1
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        loc.starts_with("http://10.0.0.99:8080/api/sessions/"),
        "307 Location 指向远端执行节点：{loc}"
    );

    rig.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_h1_rollback_switch_drains_native_session_and_blocks_dual_409() {
    #[derive(Debug)]
    struct SlowS;
    #[async_trait::async_trait]
    impl Llm for SlowS {
        fn name(&self) -> &str {
            "h1-http-slow"
        }
        async fn generate_content(
            &self,
            _r: adk_core::LlmRequest,
            _s: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::unfold(0u32, |i| async move {
                if i >= 60 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                Some((Ok(partial(&format!("h{i}"))), i + 1))
            })))
        }
    }
    let rig = HttpRig::new(Arc::new(SlowS), Vec::new()).await;
    let sid = rig.session(true).await;
    let app_b = rig.app_b.clone();
    let tok = rig.token.clone();
    let post1 = tokio::spawn(async move {
        let resp = HttpRig::run_sse_post(&app_b, sid, &tok, "first native run").await;
        assert_eq!(resp.status(), StatusCode::OK);
        read_sse_frames(resp).await
    });

    let mut active = false;
    for _ in 0..80 {
        let st = rig
            .send(
                &rig.app_b,
                Method::GET,
                &format!("/api/sessions/{sid}/run"),
                &serde_json::Value::Null,
            )
            .await;
        assert_eq!(st.status(), StatusCode::OK);
        if body_json(st).await["data"]["running"] == serde_json::json!(true) {
            active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(active);

    rig.gate.set_rollout_percent(0);
    rig.gate.set_enabled(false);
    let st = rig
        .send(
            &rig.app_b,
            Method::GET,
            &format!("/api/sessions/{sid}/run"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(
        st.status(),
        StatusCode::OK,
        "回退后在途 native 会话 run_status 仍不 307"
    );
    assert_eq!(
        body_json(st).await["data"]["running"],
        serde_json::json!(true),
        "drain-pin 期间 run_status 不漂移成 legacy running:false"
    );

    let second = HttpRig::run_sse_post(&rig.app_b, sid, &rig.token, "second must conflict").await;
    assert_eq!(
        second.status(),
        StatusCode::CONFLICT,
        "在途 native run 未完结时第二 POST 必 409"
    );

    let c = rig
        .send(
            &rig.app_b,
            Method::POST,
            &format!("/api/sessions/{sid}/cancel"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(c.status(), StatusCode::OK);
    assert_eq!(
        body_json(c).await["data"]["canceled"],
        serde_json::json!(true)
    );
    let _ = tokio::time::timeout(Duration::from_secs(10), post1).await;

    let rows_h1 = rig.run_row(sid).await;
    let info: Vec<String> = rows_h1
        .iter()
        .map(|r| {
            format!(
                "id={} state={:?} attempt={} epoch={} cancel_req={} owner={:?} err={:?}",
                r.run_id,
                r.state,
                r.attempt,
                r.lease_epoch,
                r.cancel_requested,
                r.lease_owner,
                r.error
            )
        })
        .collect();
    assert!(
        rows_h1.iter().any(|r| r.state == RunState::Cancelled),
        "H-1 非 Cancelled rows={info:?}"
    );

    assert_eq!(
        rig.assignments_count(sid).await,
        0,
        "native 执行与 drain-pin 阶段全程零 assignment 落行"
    );
    assert!(
        !rig.gate.use_native(sid).await,
        "native 排空后谓词才放该会话回 legacy"
    );
    let st_after = rig
        .send(
            &rig.app_b,
            Method::GET,
            &format!("/api/sessions/{sid}/run"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(
        st_after.status(),
        StatusCode::TEMPORARY_REDIRECT,
        "排空后才回 legacy 307 链"
    );
    assert_eq!(
        rig.assignments_count(sid).await,
        1,
        "仅回 legacy 后才由 legacy assign 落 assignment 行"
    );
    rig.cleanup().await;
}

// ---------------------------------------------------------------------------
// 复审 #1 Blocker-SSE 测试①：真实 HTTP `POST /run` SSE 与 `GET /run/stream` SSE 在会话硬删后必须
// 在有限时间内收到流 EOF（不依赖压制终态帧，也不靠 15s KeepAlive 永久挂流），且不往已删会话写新事件。
// ---------------------------------------------------------------------------

struct RigPurgeBridge(Arc<NativeControlPlane>);

impl session::SessionPurgeListener for RigPurgeBridge {
    fn before_session_purge<'a>(
        &'a self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }

    fn after_session_purge<'a>(
        &'a self,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .post_hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_hard_delete_closes_open_http_sse_streams() {
    let mut chunks: Vec<adk_core::LlmResponse> = (0..200)
        .map(|i| partial(&format!("long-chunk-{i}-")))
        .collect();
    chunks.push(final_t("should-not-reach-end-before-delete"));
    let mock = Arc::new(
        llm::test_support::MockLlm::new("http-hd-sse", vec![chunks])
            .with_chunk_delay(Duration::from_millis(80)),
    );
    let rig = HttpRig::new(mock, Vec::new()).await;
    let control = rig
        .st_b
        .native_kernel
        .as_ref()
        .map(|rt| Arc::clone(&rt.control))
        .unwrap_or_else(|| panic!("native runtime injected on B"));
    rig.st_a
        .sessions
        .set_purge_listener(Some(Arc::new(RigPurgeBridge(Arc::clone(&control)))));
    rig.st_b
        .sessions
        .set_purge_listener(Some(Arc::new(RigPurgeBridge(control))));

    let sid = rig.session(true).await;

    // 客户端 1：挂着 POST /run 的 SSE 响应体（内部 read_sse_frames 只在 EOF 时返回）。
    let app_b_post = rig.app_b.clone();
    let tok = rig.token.clone();
    let mut post_task = tokio::spawn(async move {
        let resp = HttpRig::run_sse_post(&app_b_post, sid, &tok, "流式中途请硬删会话").await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "native POST /run 必须 200 非 307"
        );
        read_sse_frames(resp).await
    });

    // 等 run 进入 Running 并流式产出一段。
    let mut running_ok = false;
    for _ in 0..80 {
        let rows = rig.run_row(sid).await;
        if rows.iter().any(|r| r.state == RunState::Running) {
            running_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(running_ok, "native run 应在超时前进入 Running");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 客户端 2：挂着 GET /run/stream 重挂流（确认 HTTP 200 非 307 并已挂上流）。
    let stream_resp = rig
        .send(
            &rig.app_b,
            Method::GET,
            &format!("/api/sessions/{sid}/run/stream"),
            &serde_json::Value::Null,
        )
        .await;
    assert_eq!(
        stream_resp.status(),
        StatusCode::OK,
        "native run/stream 必须 200 直接本机处理（非 307）"
    );
    let mut stream_task = tokio::spawn(async move { read_sse_frames(stream_resp).await });
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 通过真实 DELETE /api/sessions/{id} 路由触发 `purge`（含 listener before/after）。
    let del = rig
        .send(
            &rig.app_b,
            Method::DELETE,
            &format!("/api/sessions/{sid}"),
            &serde_json::Value::Null,
        )
        .await;
    let del_status = del.status();
    let del_body = body_json(del).await;
    assert_eq!(
        del_status,
        StatusCode::OK,
        "DELETE 硬删会话应 200：status={del_status} body={del_body}"
    );

    let post_res = tokio::time::timeout(Duration::from_secs(5), &mut post_task).await;
    if post_res.is_err() {
        post_task.abort();
    }
    assert!(
        post_res.is_ok(),
        "Blocker-SSE：硬删后 POST /run 已连 HTTP SSE 必须在 5s 内 EOF（返回流结束）"
    );
    let stream_res = tokio::time::timeout(Duration::from_secs(5), &mut stream_task).await;
    if stream_res.is_err() {
        stream_task.abort();
    }
    assert!(
        stream_res.is_ok(),
        "Blocker-SSE：硬删后 run/stream 已挂 HTTP SSE 必须在 5s 内 EOF"
    );

    let session_still_there = db_entities::sessions::Entity::find_by_id(sid)
        .one(rig.st_b.db.conn())
        .await
        .unwrap_or_else(|e| panic!("query sessions: {e}"))
        .is_some();
    assert!(!session_still_there, "purge 后会话行不存在");
    for _ in 0..2 {
        let ev_count = db_entities::session_events::Entity::find()
            .filter(db_entities::session_events::Column::SessionId.eq(sid))
            .all(rig.st_b.db.conn())
            .await
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        assert_eq!(ev_count, 0, "硬删后零新 session_events 写入");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    rig.cleanup().await;
}
