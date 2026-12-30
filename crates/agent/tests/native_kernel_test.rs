//! 原生多节点垂直切片集成测试（第一批：SSE 跨节点 / run_status / cancel / 审批跨节点 / steer）。
//! 全部离线脚本假模型，零外部 LLM API 额度，零 Redis/Docker/外部服务。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, OnConflict, RunState};
use adk_model::ScriptedResponse;
use adk_session::SessionService as _;
use agent::native_kernel::NativeKernelConfig;
use config::HaSection;
use harness::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

#[test]
fn config_defaults_native_full_rollout_and_retain_finished_none() {
    // P5 口径：native 是唯一执行路径——开关/灰度/白名单配置面（`enabled`/
    // `rollout_percent`/`whitelist` 字段与 [ha] `native_kernel_enabled`/
    // `native_kernel_rollout_percent`）已随 legacy 残留清零整体删除（无字段即无
    // 默认值——本测试锁定派生配置的队列与 GC 口径不变）。
    let ha = HaSection::default();
    let kc = NativeKernelConfig::from(&ha);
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
async fn t4_p2_unexpected_confirmation_parks_with_card_not_failed() {
    // P2 替换 P1 `confirmation_leak` 运行期防呆：工具触发人工确认不再报 Failed +
    // RunError，而是真正 park 进 `Waiting(not_before=NULL)` + 业务窄表审批卡 +
    // legacy 同形 Held 挂起帧（`RunInterrupted{reason: RUN_HELD_REASON}`）。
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
    let gate = Arc::new(approval::ApprovalGateImpl::new(fx.db.clone()));

    let llm = Arc::new(adk_model::ScriptedLlm::new(
        "t4-p2-park",
        vec![
            ScriptedResponse::function_call("prep_step", serde_json::json!({"step": 1})),
            ScriptedResponse::function_call("danger_step", serde_json::json!({"step": 2})),
            ScriptedResponse::text("approved-and-finished"),
        ],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node_full(
        &cfg,
        stores_a,
        models,
        true,
        None,
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );

    let stores_b = fx.stores().await;
    let control_b = fx.node_control_full(
        &cfg,
        stores_b.clone(),
        Some(gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let input = run_input("biz-t4-p2", "先准备再执行危险操作");
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(15)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "终态帧唯一：{events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            wire::SseEvent::RunInterrupted { reason, .. } if reason == wire::RUN_HELD_REASON
        )),
        "必须发 Held 挂起帧（RunInterrupted + RUN_HELD_REASON）而非 RunError：{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunError { .. })),
        "P2 不再把人工确认当错误：{events:?}"
    );
    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        rec.state,
        RunState::Waiting,
        "工具确认必须 park 进 Waiting：{:?}",
        rec.state
    );
    assert_eq!(
        done_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "前置无确认工具已执行 1 次"
    );
    assert_eq!(
        held_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "需确认工具未获批绝不执行"
    );
    let st = control_b
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("st: {e}"));
    assert!(!st.running, "挂起不得报 running：{st:?}");
    assert!(st.has_active_row, "Waiting 仍是活跃行：{st:?}");

    // 框架 pending 在册（REST 回填的 call_id↔fingerprint 映射源）——P1 防呆
    // 「收口后清空」已随防呆退役：P2 必须**保留** pending 供回填。
    let scope =
        adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let pending = stores_b
        .approvals
        .pending(&scope)
        .await
        .unwrap_or_else(|e| panic!("pending: {e}"));
    assert_eq!(pending.len(), 1, "框架 pending 恰 1 条：{pending:?}");

    // 业务窄表卡片（前端 GET /approvals 数据源）
    let cards = db_entities::approval_pending::Entity::find()
        .filter(db_entities::approval_pending::Column::SessionId.eq(session))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("cards: {e}"));
    assert_eq!(cards.len(), 1, "窄表卡片恰 1 条：{cards:?}");
    assert_eq!(cards[0].tool, "danger_step");

    if let Some(w) = node_a.worker.as_ref() {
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
        .steer(tenant, owner, session, payload.to_string(), Vec::new())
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
    worker.shutdown(Duration::from_secs(5)).await;
    fx.cleanup().await;
}

/// 步进计数工具（长任务回归用）：只计数回显，零副作用。
struct CountStepTool {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl std::fmt::Debug for CountStepTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CountStepTool").finish()
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for CountStepTool {
    fn name(&self) -> &str {
        "count_step"
    }
    fn description(&self) -> &str {
        "步进计数测试工具"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(serde_json::json!({ "ok": true, "args": args }))
    }
}

/// 长任务预算回归（小票修复：装配默认 max_iterations 8→50，单源
/// builder::DEFAULT_MAX_ITERATIONS）：≥10 步工具调用（12 步异参连击——异参防
/// LoopGuard「4 连同」误伤）在 native executor 真装配（executor.rs 引用单源
/// 常量的消费点）下完整走完。旧 8 步硬顶会在第 9 轮 yield
///「Max iterations (8) exceeded」掐死本用例；50 步预算零撞顶。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t10_long_task_twelve_tool_steps_complete_under_default_cap() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let toolset = build_registry(vec![Arc::new(CountStepTool {
        calls: Arc::clone(&calls),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // 12 轮异参工具调用 + 1 轮文本收尾（脚本条目=一次模型调用，按次序消耗）
    let mut script = Vec::new();
    for step in 0..12u32 {
        script.push(ScriptedResponse::function_call(
            "count_step",
            serde_json::json!({ "step": step }),
        ));
    }
    script.push(ScriptedResponse::text("long-task-done"));
    let (_llm, models) = scripted_provider(script);

    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let mut rx = fx
        .bus_for_node()
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("订阅失败：{e}"));

    let input = run_input("biz-longtask", "十二步长任务");
    let sub = node
        .control
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let events = collect_until_terminal(&mut rx, Duration::from_secs(30)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "终态帧必须恰 1 个，实际：{events:?}"
    );
    assert!(
        matches!(events.last(), Some(wire::SseEvent::RunFinished { run_id }) if run_id == "biz-longtask"),
        "12 步工具连击必须以 RunFinished 收口（撞顶则是 RunError），实际：{:?}",
        events.last()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunError { .. })),
        "默认 50 步预算下不允许任何 RunError（旧 8 步硬顶在此必撞），实际：{events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        12,
        "12 步工具调用必须全部真执行（≥10 步不撞顶回归线）"
    );
    let rec = stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run row missing"));
    assert_eq!(rec.state, RunState::Completed);

    if let Some(w) = node.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
