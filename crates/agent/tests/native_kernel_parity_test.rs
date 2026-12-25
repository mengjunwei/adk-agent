//! P1 执行 parity 测试：附件归一化已在其他文件覆盖，本文件补 precompact 首 attempt 触发/恢复不重压
//! 与 board digest/pending drain 一次性消费对齐。全离线假模型。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{Content, Event, Llm, LlmRequest, LlmResponseStream, OnConflict, Part, RunState};
use adk_session::SessionService as _;
use agent::native_kernel::{NativeModelProvider, NativeModelSpec};
use futures::StreamExt;
use uuid::Uuid;

use harness::*;

struct ParityModelProvider {
    model: Arc<dyn Llm>,
    window: u64,
}

impl std::fmt::Debug for ParityModelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParityModelProvider").finish()
    }
}

#[async_trait::async_trait]
impl NativeModelProvider for ParityModelProvider {
    async fn resolve_model(
        &self,
        _t: Uuid,
        _s: Uuid,
        _o: Option<Uuid>,
    ) -> util::AppResult<NativeModelSpec> {
        Ok(NativeModelSpec {
            model: self.model.clone(),
            model_id: Uuid::nil(),
            context_window: self.window,
            thinking_effort: None,
            provider_digest: "parity-model".into(),
        })
    }
}

fn deps_with_board(
    fx: &ClusterFixture,
    board: Option<Arc<board::BoardStore>>,
) -> Arc<agent::AgentDeps> {
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: fx.dir.join("obj").display().to_string(),
        bucket: String::new(),
    };
    let s1 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("s1: {e}"));
    let s2 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("s2: {e}"));
    Arc::new(agent::AgentDeps {
        db: fx.db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(fx.db.clone(), s1)),
        sessions: Arc::new(session_store::DbSessionService::new(
            fx.db.clone(),
            transcript::TranscriptStore::new(fx.db.clone(), s2),
        )),
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
            fx.db.clone(),
            Arc::new(FixedKeyProvider([7u8; 32])),
        )))),
        tools: fx.tools.clone(),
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
        board,
        subagent: Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        attended_runs: None,
        audit: None,
    })
}

fn spawn_parity_node(
    fx: &ClusterFixture,
    cfg: &agent::native_kernel::NativeKernelConfig,
    stores: Arc<agent::native_kernel::NativeStores>,
    deps: Arc<agent::AgentDeps>,
    model: Arc<dyn Llm>,
    window: u64,
) -> Arc<agent::native_kernel::NativeWorker> {
    let slice = Arc::new(agent::native_kernel::SliceRunStore::new(
        stores.inner_runs.clone(),
    ));
    let exec = Arc::new(agent::native_kernel::NativeExecutor::new(
        cfg.clone(),
        deps,
        Arc::new(ParityModelProvider { model, window }),
        stores,
        slice,
        fx.bus_for_node(),
    ));
    Arc::new(agent::native_kernel::NativeWorker::spawn(&exec))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parity_precompact_runs_initial_attempt_only_not_on_crash_recovery() {
    #[derive(Debug)]
    struct PrecompactCrashLlm {
        summary_calls: Arc<AtomicUsize>,
        run_calls: Arc<AtomicUsize>,
        started_run: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl Llm for PrecompactCrashLlm {
        fn name(&self) -> &str {
            "precompact-crash-llm"
        }
        async fn generate_content(
            &self,
            req: LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<LlmResponseStream> {
            let texts: String = req
                .contents
                .iter()
                .flat_map(|c| c.parts.iter())
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if texts
                .contains("The following is a conversation history between a user and an AI agent")
            {
                self.summary_calls.fetch_add(1, Ordering::SeqCst);
                let mut r = adk_core::LlmResponse::new(
                    Content::new("model").with_text("compacted-summary"),
                );
                r.turn_complete = true;
                return Ok(Box::pin(futures::stream::once(async move { Ok(r) })));
            }
            let n = self.run_calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.started_run.store(true, Ordering::SeqCst);
                let p = partial_text("initial-partial-before-crash");
                return Ok(Box::pin(
                    futures::stream::once(async move { Ok(p) }).chain(futures::stream::pending()),
                ));
            }
            Ok(Box::pin(futures::stream::once(async move {
                Ok(final_text("resumed-final-answer"))
            })))
        }
    }

    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    // 预置 30 条历史文本事件 + 超小窗口（60 token → 阈值 48）使 precompact 必触发。
    for i in 0..30 {
        let mut ev = Event::new(format!("hist-{i}"));
        ev.author = if i % 2 == 0 { "user" } else { "root" }.into();
        ev.llm_response.content = Some(
            Content::new(ev.author.clone())
                .with_text(format!("历史消息 {i} {}", "长内容".repeat(20))),
        );
        fx.sessions
            .append_event(&session.to_string(), ev)
            .await
            .unwrap_or_else(|e| panic!("hist append: {e}"));
    }

    let summary_calls = Arc::new(AtomicUsize::new(0));
    let run_calls = Arc::new(AtomicUsize::new(0));
    let started_run = Arc::new(AtomicBool::new(false));
    let model = Arc::new(PrecompactCrashLlm {
        summary_calls: summary_calls.clone(),
        run_calls: run_calls.clone(),
        started_run: started_run.clone(),
    });
    let stores_a = fx.stores().await;
    let stores_b = fx.stores().await;
    let cfg = agent::native_kernel::NativeKernelConfig {
        lease_ttl: Duration::from_millis(800),
        poll_interval: Duration::from_millis(25),
        max_attempts: 5,
        ..simple_cfg()
    };
    let deps_a = deps_with_board(&fx, None);
    let deps_b = deps_with_board(&fx, None);
    let w_a = spawn_parity_node(&fx, &cfg, stores_a.clone(), deps_a, model.clone(), 60);
    let control = fx.node_control(&cfg, stores_a.clone());
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("pre-biz", "触发预压缩并崩溃"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until(
        "precompact 已执行且首轮模型开始",
        Duration::from_secs(15),
        || {
            let s = summary_calls.clone();
            let r = started_run.clone();
            async move { s.load(Ordering::SeqCst) >= 1 && r.load(Ordering::SeqCst) }
        },
    )
    .await;
    let summaries_at_crash = summary_calls.load(Ordering::SeqCst);
    w_a.abort();
    // 确认 A 崩溃后无孤儿心跳（租约窗口内不变）。
    tokio::time::sleep(Duration::from_millis(100)).await;

    let _w_b = spawn_parity_node(&fx, &cfg, stores_b.clone(), deps_b, model.clone(), 60);
    wait_until("崩溃恢复后 run Completed", Duration::from_secs(15), || {
        let runs = stores_b.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;

    assert_eq!(
        summary_calls.load(Ordering::SeqCst),
        summaries_at_crash,
        "precompact 只在初始 attempt 运行，租约恢复 attempt 绝不重复摘要压缩（次数不增加）"
    );
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parity_board_pending_drained_once_into_user_turn() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let board = Arc::new(board::BoardStore::new(fx.db.clone()));
    board
        .enqueue_pending(session, 1, "BOARD-ENVELOPE-MARKER-XYZ")
        .await
        .unwrap_or_else(|e| panic!("enqueue pending: {e}"));
    assert_eq!(board.pending_count(session).await, 1);

    let llm = Arc::new(adk_model::ScriptedLlm::new(
        "board-model",
        vec![adk_model::ScriptedResponse::text("board-done")],
    ));
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let deps = deps_with_board(&fx, Some(board.clone()));
    let w = spawn_parity_node(&fx, &cfg, stores.clone(), deps, llm.clone(), 128_000);
    let control = fx.node_control(&cfg, stores.clone());
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("board-biz", "原始任务"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("board run Completed", Duration::from_secs(10), || {
        let runs = stores.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;

    assert_eq!(
        board.pending_count(session).await,
        0,
        "pending 已消费（drain consumed 标记一次）"
    );
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1);
    let text: String = reqs[0]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("BOARD-ENVELOPE-MARKER-XYZ"),
        "drain 的 board 通知注入首轮 user turn：{text}"
    );
    w.shutdown(Duration::from_secs(5)).await;
    fx.cleanup().await;
}
