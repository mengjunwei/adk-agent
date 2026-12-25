//! 原生多节点垂直切片集成测试（第一批：SSE 跨节点 / run_status / cancel / 审批跨节点 / steer）。
//! 全部离线脚本假模型，零外部 LLM API 额度，零 Redis/Docker/外部服务。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{ApprovalScope, Llm, OnConflict, RunState, ToolApproval};
use adk_model::ScriptedResponse;
use adk_session::SessionService as _;
use agent::native_kernel::NativeKernelConfig;
use config::HaSection;
use harness::*;

#[test]
fn config_switch_defaults_off_and_retain_finished_none() {
    let ha = HaSection::default();
    assert!(!ha.native_kernel_enabled);
    let kc = NativeKernelConfig::from(&ha);
    assert!(!kc.enabled);
    assert_eq!(kc.queue, agent::native_kernel::NATIVE_QUEUE);
    let wc = kc.worker_config("w-test");
    assert!(
        wc.retain_finished.is_none(),
        "R-2：原生 worker 必须恒关闭自动 prune"
    );
    assert!(
        adk_server::background::DurableWorkerConfig::default()
            .retain_finished
            .is_some(),
        "框架默认 retain_finished=Some(24h)，证明关闭确有必要"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_cross_node_sse_realtime_full_deltas_and_single_terminal() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "t1",
        vec![vec![
            partial_text("你好，"),
            partial_text("原生多节点"),
            final_text("世界"),
        ]],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(mock as Arc<dyn Llm>));
    let stores_a = fx.stores().await;
    let cfg = simple_cfg();
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);

    let bus_b = bus::EventBus::new(Arc::clone(&fx.broker) as Arc<dyn kv_core::PubSub>);
    let mut sub_rx = bus_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("B 订阅失败：{e}"));

    let input = run_input("biz-t1", "打个招呼");
    let control_b = fx.node_control(&cfg, fx.stores().await);
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let events = collect_until_terminal(&mut sub_rx, Duration::from_secs(15)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "终态帧必须恰 1 个，实际：{events:?}"
    );
    assert!(
        matches!(events.last(), Some(wire::SseEvent::RunFinished { run_id }) if run_id == "biz-t1"),
        "末帧必须 RunFinished，实际：{:?}",
        events.last()
    );
    assert!(matches!(
        events.first(),
        Some(wire::SseEvent::RunStarted { .. })
    ));
    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            wire::SseEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert!(deltas.len() >= 2, "必须收到多帧实时增量，实际：{deltas:?}");
    let joined = deltas.concat();
    assert!(
        joined.contains("你好") && joined.contains("世界"),
        "增量拼回完整正文：{joined}"
    );

    let st = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("status: {e}"));
    assert!(!st.running);
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run row missing"));
    assert_eq!(rec.state, RunState::Completed);

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_cross_node_run_status_from_store_not_local_registry() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let toolset = build_registry(vec![Arc::new(SlowEchoTool {
        delay: Duration::from_millis(800),
        started: Arc::clone(&started),
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active,
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let (_llm, models) = scripted_provider(vec![
        ScriptedResponse::function_call("slow_echo", serde_json::json!({"v": 1})),
        ScriptedResponse::text("ok-done"),
    ]);
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a, models, true, None);

    let control_b = fx.node_control(&cfg, fx.stores().await);
    let input = run_input("biz-t2", "慢工具");
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until("A 工具开始", Duration::from_secs(10), || {
        let s = Arc::clone(&started);
        async move { s.load(std::sync::atomic::Ordering::SeqCst) }
    })
    .await;
    let st = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert!(st.running, "B 节点必须查到远端执行中的 run：{st:?}");
    assert_eq!(st.business_run_id.as_deref(), Some("biz-t2"));
    assert_eq!(
        st.durable_run_id.as_deref(),
        Some(sub.durable_run_id.as_str())
    );
    assert_eq!(st.state, Some(RunState::Running));

    wait_until("run 完成", Duration::from_secs(15), || {
        let c = Arc::clone(&control_b);
        async move {
            c.run_status(tenant, session)
                .await
                .map(|x| !x.running)
                .unwrap_or(false)
        }
    })
    .await;
    let st_after = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert!(!st_after.running);

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_cross_node_cancel_via_request_cancel_to_cancelled() {
    #[derive(Debug)]
    struct SlowStreamLlm;
    #[async_trait::async_trait]
    impl Llm for SlowStreamLlm {
        fn name(&self) -> &str {
            "slow-stream"
        }
        async fn generate_content(
            &self,
            _req: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            let s = futures::stream::unfold(0usize, |i| async move {
                if i >= 100 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
                Some((Ok(partial_text(&format!("chunk-{i} "))), i + 1))
            });
            Ok(Box::pin(s))
        }
    }
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(Arc::new(SlowStreamLlm)));
    let cfg = NativeKernelConfig {
        lease_ttl: Duration::from_millis(900),
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);

    let mut bus_rx = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let input = run_input("biz-t3", "长流式");
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until("进入 Running", Duration::from_secs(10), || {
        let c = Arc::clone(&control_b);
        async move {
            c.run_status(tenant, session)
                .await
                .map(|st| st.state == Some(RunState::Running))
                .unwrap_or(false)
        }
    })
    .await;
    let first = tokio::time::timeout(Duration::from_secs(3), bus_rx.recv())
        .await
        .ok()
        .flatten();
    assert!(first.is_some(), "取消前应已有实时帧");

    let started_at = std::time::Instant::now();
    let fired = control_b
        .cancel(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert!(fired, "跨节点 cancel 必须命中非终态 run");

    wait_until("store 终态 Cancelled", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Cancelled) }
    })
    .await;
    let elapsed = started_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "取消收口耗时应远小于不取消的 12s，实际 {elapsed:?}"
    );
    let rest = collect_until_terminal(&mut bus_rx, Duration::from_secs(5)).await;
    let all: Vec<wire::SseEvent> = first.into_iter().chain(rest).collect();
    let interrupted = all
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunInterrupted { .. }))
        .count();
    let finished = all
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunFinished { .. }))
        .count();
    let errors = all
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunError { .. }))
        .count();
    assert_eq!(interrupted, 1, "取消必须恰 1 帧 RunInterrupted：{all:?}");
    assert_eq!(finished, 0, "取消后不得发 RunFinished");
    assert_eq!(errors, 0, "取消不得发 RunError");
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.state, RunState::Cancelled);
    assert!(rec.cancel_requested);
    assert!(
        rec.lease_owner.is_none(),
        "取消收口后租约必须释放（无孤儿租约）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_approval_park_sql_store_decide_on_other_node_wake_no_reexecute() {
    let done_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let held_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let toolset = build_registry(vec![
        Arc::new(CountedApprovalTool {
            name: "prep_step".into(),
            require_confirm: false,
            calls: Arc::clone(&done_calls),
        }),
        Arc::new(CountedApprovalTool {
            name: "danger_step".into(),
            require_confirm: true,
            calls: Arc::clone(&held_calls),
        }),
    ]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let llm = Arc::new(adk_model::ScriptedLlm::new(
        "t4-script",
        vec![
            ScriptedResponse::function_call("prep_step", serde_json::json!({"step": 1})),
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 2})),
            ScriptedResponse::text("approval-resume-completed"),
        ],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a, models.clone(), true, None);

    let stores_b = fx.stores().await;
    let control_b = fx.node_control(&cfg, stores_b.clone());
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-t4", "先准备再执行危险操作");
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until("park 为 Waiting/AwaitingApproval", Duration::from_secs(15), || {
        let runs = stores_b.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move {
            matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Waiting
                && matches!(&r.checkpoint, Some(adk_core::RunCheckpointRef::AwaitingApproval { fingerprints, .. }) if !fingerprints.is_empty()))
        }
    })
    .await;
    let parked_rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    let fingerprint = match &parked_rec.checkpoint {
        Some(adk_core::RunCheckpointRef::AwaitingApproval { fingerprints, .. }) => {
            fingerprints[0].clone()
        }
        other => panic!("checkpoint 应为 AwaitingApproval，实际 {other:?}"),
    };
    assert_eq!(parked_rec.attempt, 1, "park 不消耗额外 attempt");
    assert!(parked_rec.lease_owner.is_none(), "park 必须释放租约");
    let parked_status = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert!(
        parked_status.unfinished
            && !parked_status.running
            && parked_status.state == Some(RunState::Waiting)
    );
    assert_eq!(
        done_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "挂起前 prep_step 已执行一次"
    );
    assert_eq!(
        held_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "未批准前 danger_step 绝不执行"
    );

    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let pending_before = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert!(
        pending_before.iter().any(|p| p.fingerprint == fingerprint),
        "框架 SQL ApprovalStore 中应有该 pending（SqliteApprovalStore）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;

    let woken = control_b
        .approve(&scope, &fingerprint, ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("approve: {e}"));
    assert!(woken, "approve 必须唤醒目标 run");

    let node_c = fx.spawn_node(&cfg, fx.stores().await, models, true, None);

    let mut all_frames = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(ev) = bus_b.recv().await {
            let is_final =
                matches!(&ev, wire::SseEvent::RunFinished { run_id } if run_id == "biz-t4");
            all_frames.push(ev);
            if is_final {
                break;
            }
        }
    })
    .await;
    assert!(
        all_frames
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { run_id } if run_id == "biz-t4")),
        "外部节点 wake 后必须收到最终 RunFinished，实际帧：{all_frames:?}"
    );
    assert_eq!(
        done_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "已完成 prep_step 在审批恢复后零二次执行"
    );
    assert_eq!(
        held_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "获批 held 工具恰好执行一次"
    );

    let final_rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        final_rec.state,
        RunState::Completed,
        "run 应收口 Completed 而非 AwaitingApproval 死循环：{final_rec:?}"
    );
    assert_eq!(
        final_rec.attempt, 1,
        "Waiting wake claim 不增 attempt（run_store.rs:178）"
    );

    let requests = llm.requests();
    assert_eq!(
        requests.len(),
        3,
        "三次模型调用（call1/call2/恢复后最终轮），实际 {}",
        requests.len()
    );
    let last = &requests[2];
    let texts: String = last
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            adk_core::Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        texts.contains("先准备再执行危险操作"),
        "恢复轮模型仍见完整历史用户输入：{texts}"
    );
    let fr_count = last
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter(|p| matches!(p, adk_core::Part::FunctionResponse { .. }))
        .count();
    assert!(
        fr_count >= 2,
        "模型请求含已完成与恢复工具两条结果，实际 {fr_count}"
    );

    assert!(
        !control_b
            .run_status(tenant, session)
            .await
            .unwrap_or_else(|e| panic!("st: {e}"))
            .running
    );
    if let Some(w) = node_c.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t9_cross_node_steer_via_shared_inbox_runner_steer_safe_point() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let toolset = build_registry(vec![Arc::new(SlowEchoTool {
        delay: Duration::from_millis(450),
        started: Arc::clone(&started),
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let llm = Arc::new(adk_model::ScriptedLlm::new(
        "t9-steer",
        vec![
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"v": 1})),
            ScriptedResponse::text("steer-applied-final"),
        ],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a, models, true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-t9", "先做慢工具");
    control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("慢工具开始", Duration::from_secs(10), || {
        let s = Arc::clone(&started);
        async move { s.load(std::sync::atomic::Ordering::SeqCst) }
    })
    .await;
    let payload = "STEER-CROSS-NODE-PAYLOAD-99";
    let steer_id = control_b
        .steer(tenant, owner, session, payload.to_string())
        .await
        .unwrap_or_else(|e| panic!("steer: {e}"));
    assert!(!steer_id.is_empty());

    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(15)).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "run 正常完成：{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::SteerAccepted { .. })),
        "B 收到 SteerAccepted SSE：{events:?}"
    );

    let reqs = llm.requests();
    assert!(reqs.len() >= 2, "至少 2 轮模型调用");
    let second_texts: String = reqs[1]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            adk_core::Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        second_texts.contains(payload),
        "下一安全点模型请求包含跨节点 steer 内容：{second_texts}"
    );

    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let sess = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("sess: {e}"));
    let steer_events: Vec<_> = sess
        .events()
        .all()
        .into_iter()
        .filter(|e| e.actions.steering.is_some())
        .collect();
    assert_eq!(
        steer_events.len(),
        1,
        "带 SteeringMarker 的 user 事件恰落 1 条"
    );
    assert_eq!(steer_events[0].author, "user");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// R-4 / solo 兼容：单进程单池 SQLite + 同一个 SliceRunStore/EventBus 实例由 worker 与
/// 控制面共享（不启任何跨节点副本），同一套原生内核零特判跑通全流程。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn solo_single_process_sqlite_same_kernel_end_to_end() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // 单一 SQLite 连接池 NativeStores（非多池），框架原生三张表 + steer 表全在该池库文件。
    let pool_stores = fx.stores().await;
    let shared_slice = Arc::new(agent::native_kernel::SliceRunStore::new(
        pool_stores.inner_runs.clone(),
    ));
    let shared_bus = fx.bus_for_node();
    let (_llm, models) = scripted_provider(vec![ScriptedResponse::text("solo-native-ok")]);
    let cfg = simple_cfg();
    let deps = fx.make_deps();
    let executor = Arc::new(agent::native_kernel::NativeExecutor::new(
        cfg.clone(),
        deps.clone(),
        models,
        pool_stores.clone(),
        shared_slice.clone(),
        shared_bus.clone(),
    ));
    let mut rx = shared_bus
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let worker = agent::native_kernel::NativeWorker::spawn(&executor);
    let control = agent::native_kernel::NativeControlPlane::new(
        cfg,
        deps,
        shared_slice,
        pool_stores.clone(),
        shared_bus,
    );
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("solo-biz", "solo 单进程验证"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let events = collect_until_terminal(&mut rx, Duration::from_secs(10)).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { run_id } if run_id == "solo-biz")),
        "{events:?}"
    );
    let rec = pool_stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.state, RunState::Completed);
    assert!(
        !control
            .run_status(tenant, session)
            .await
            .unwrap_or_else(|e| panic!("st: {e}"))
            .running
    );
    worker.shutdown().await;
    fx.cleanup().await;
}
