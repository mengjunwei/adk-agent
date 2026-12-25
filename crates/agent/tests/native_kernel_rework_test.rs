//! P1 评审返工 Medium 回归测试：
//! - M-P1-1：上一 run 终态行/帧发射未完结窗口内 `run_status`/`use_native` 不提前报空闲/解钉，
//!   并发 `submit` 下一 run 不串 delta、transcript `RUN_FINISHED(run1)` 恒早于 `RUN_STARTED(run2)`；
//! - M-P1-2：会话写短锁使用独立 `native-tx-write:{id}` 命名空间，全程不抢 `session:{id}` 跨链 guard，
//!   外部持有写短锁时 `submit` 不报假 409；
//! - M-P1-5：恢复 user 判据覆盖「user 行已落库但 `Session` checkpoint 未写（`checkpoint` 仍 Graph/None）」窗口。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{Content, DurableRunStore, Event, LeaseStore as _, RunFilter, RunState};
use adk_model::ScriptedResponse;
use adk_session::SessionService as _;
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeExecutor, NativeKernelConfig, NativeWorker,
    SessionFrameBus, SliceRunStore, user_turn_already_persisted,
};
use tokio::sync::mpsc;
use util::AppResult;
use uuid::Uuid;

use harness::*;

struct BlockingTerminalBus {
    inner: TestFrameBus,
    block_biz_run_id: String,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    blocked_once: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for BlockingTerminalBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingTerminalBus").finish()
    }
}

impl SessionFrameBus for BlockingTerminalBus {
    fn publish_frame<'a>(
        &'a self,
        session_id: Uuid,
        event: wire::SseEvent,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            let should_block = matches!(
                &event,
                wire::SseEvent::RunFinished { run_id }
                    if run_id == &self.block_biz_run_id
            ) && !self
                .blocked_once
                .swap(true, std::sync::atomic::Ordering::SeqCst);
            if should_block {
                self.entered.notify_one();
                let _ = tokio::time::timeout(Duration::from_secs(6), self.release.notified()).await;
            }
            self.inner.publish_frame(session_id, event).await
        })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: Uuid,
    ) -> futures::future::BoxFuture<'a, AppResult<mpsc::Receiver<wire::SseEvent>>> {
        self.inner.subscribe_session(session_id)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mp1_1_terminal_emit_window_pins_status_and_serializes_next_run_order() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let (_, models) = scripted_provider(vec![
        ScriptedResponse::text("answer-one"),
        ScriptedResponse::text("answer-two"),
    ]);
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let deps = fx.make_deps();
    let slice_runs = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
    let bus = Arc::new(BlockingTerminalBus {
        inner: TestFrameBus {
            bus: bus::EventBus::new(Arc::clone(&fx.broker) as Arc<dyn kv_core::PubSub>),
        },
        block_biz_run_id: "biz-mp11-1".into(),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        blocked_once: std::sync::atomic::AtomicBool::new(false),
    });
    let frames: Arc<dyn SessionFrameBus> = bus.clone();
    let executor = Arc::new(NativeExecutor::new(
        cfg.clone(),
        deps.clone(),
        models,
        stores.clone(),
        slice_runs.clone(),
        frames.clone(),
    ));
    let worker = Arc::new(NativeWorker::spawn(&executor));
    let gate = NativeAdmissionGate::new(
        &cfg,
        fx.db.clone(),
        slice_runs.clone() as Arc<dyn DurableRunStore>,
    )
    .with_steer_store(stores.steer.clone());

    let control = Arc::new(NativeControlPlane::new(
        cfg.clone(),
        deps,
        slice_runs,
        stores.clone(),
        frames,
    ));

    let sub1 = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp11-1", "第一问"),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit1: {e}"));

    tokio::time::timeout(Duration::from_secs(6), bus.entered.notified())
        .await
        .unwrap_or_else(|_| panic!("应进入 Run1 终态帧发布阻塞窗口"));
    // 此刻 `adk_runs` 行已 finish 为 Completed、transcript 行已落，但终态 bus 帧尚未发出。
    let st_mid = control
        .run_status(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("run_status mid: {e}"));
    assert!(
        st_mid.unfinished,
        "M-P1-1：终态行/帧未全部就绪前 run_status.unfinished 必须保持 true：{st_mid:?}"
    );
    assert!(
        !st_mid.has_active_row,
        "收尾窗口 adk_runs 已无活跃非终态行：has_active_row 应为 false（run_stream 走回放 EOF）：{st_mid:?}"
    );
    gate.set_enabled(false);
    gate.set_rollout_percent(0);
    assert!(
        gate.use_native(session).await,
        "M-P1-1：终态发射未完结窗口 drain-pin 仍钉在 native（即使开关已调 0）"
    );

    let c2 = control.clone();
    let mut t2 = tokio::spawn(async move {
        c2.submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp11-2", "第二问"),
            adk_core::OnConflict::Reject,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !t2.is_finished(),
        "Run1 终态帧未发完前 Run2 submit 不得抢跑入队"
    );
    let active_rows = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string())
                .states([RunState::Queued, RunState::Running, RunState::Waiting]),
        )
        .await
        .unwrap_or_else(|e| panic!("list active: {e}"));
    assert!(
        active_rows.is_empty(),
        "窗口内 Run2 尚未写入 adk_runs 非终态行"
    );

    bus.release.notify_one();
    let sub2 = tokio::time::timeout(Duration::from_secs(5), &mut t2)
        .await
        .unwrap_or_else(|_| panic!("Run2 submit 超时未完成"))
        .unwrap_or_else(|e| panic!("t2 join: {e}"))
        .unwrap_or_else(|e| panic!("submit2: {e}"));
    assert_ne!(sub1.durable_run_id, sub2.durable_run_id);

    // 等 Run2 也完整完成（含终态发射完成）。
    wait_until(
        "Run2 完成且终态发射沉降",
        Duration::from_secs(10),
        || {
            let c = control.clone();
            let s = stores.steer.clone();
            let q = cfg.queue.clone();
            async move {
                let st_done = matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished && !st.running);
                let pend_none = matches!(s.session_pending_terminal_biz(&q, session).await, Ok(None));
                st_done && pend_none
            }
        },
    )
    .await;
    assert!(
        !gate.use_native(session).await,
        "全部 native 行与终态发射排空后，开关关闭会话才解除 native 钉住"
    );

    let rows = fx
        .transcript_reader()
        .read(session, 0, 200)
        .await
        .unwrap_or_else(|e| panic!("read transcript: {e}"));
    let pos_of = |kind: i16, biz: &str| -> usize {
        rows.iter()
            .position(|r| {
                r.kind == kind
                    && r.meta
                        .as_ref()
                        .and_then(|m| m.get("runId"))
                        .and_then(serde_json::Value::as_str)
                        == Some(biz)
            })
            .unwrap_or_else(|| panic!("缺少 kind={kind} runId={biz} 行：{rows:?}"))
    };
    let fin1 = pos_of(transcript::EventKind::RUN_FINISHED, "biz-mp11-1");
    let start2 = pos_of(transcript::EventKind::RUN_STARTED, "biz-mp11-2");
    assert!(
        fin1 < start2,
        "transcript 恒满足 RUN_FINISHED(run1) 早于 RUN_STARTED(run2)：fin1={fin1}, start2={start2}"
    );

    worker.shutdown(Duration::from_secs(5)).await;
    drop(t2);
    drop(control);
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// M-P1-2：记录底层 LeaseStore 收到的全部 acquire resource key
// ---------------------------------------------------------------------------

struct SpyLeaseStore {
    inner: adk_core::InMemoryLeaseStore,
    acquire_resources: Mutex<Vec<String>>,
}

impl SpyLeaseStore {
    fn take_resources(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .acquire_resources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[async_trait::async_trait]
impl adk_core::LeaseStore for SpyLeaseStore {
    async fn acquire(
        &self,
        resource: &str,
        owner: &str,
        ttl: Duration,
    ) -> adk_core::Result<Option<adk_core::lease::Lease>> {
        self.acquire_resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(resource.to_string());
        self.inner.acquire(resource, owner, ttl).await
    }

    async fn renew(
        &self,
        lease: &adk_core::lease::Lease,
        ttl: Duration,
    ) -> adk_core::Result<adk_core::lease::Lease> {
        self.inner.renew(lease, ttl).await
    }

    async fn release(&self, lease: &adk_core::lease::Lease) -> adk_core::Result<()> {
        self.inner.release(lease).await
    }

    async fn current(&self, resource: &str) -> adk_core::Result<Option<adk_core::lease::Lease>> {
        self.inner.current(resource).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mp1_2_write_short_lock_separate_namespace_no_false_409() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let (_, models) = scripted_provider(vec![
        ScriptedResponse::text("r1-done"),
        ScriptedResponse::text("r2-done"),
    ]);
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let spy_store = Arc::new(SpyLeaseStore {
        inner: adk_core::InMemoryLeaseStore::new(),
        acquire_resources: Mutex::new(Vec::new()),
    });
    let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(
        spy_store.clone() as Arc<dyn adk_core::LeaseStore>,
    ));
    let deps = fx.make_deps_with(leases, None);
    let slice_runs = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
    let frames = fx.bus_for_node();
    let executor = Arc::new(NativeExecutor::new(
        cfg.clone(),
        deps.clone(),
        models,
        stores.clone(),
        slice_runs.clone(),
        frames.clone(),
    ));
    let worker = NativeWorker::spawn(&executor);
    let control = Arc::new(NativeControlPlane::new(
        cfg.clone(),
        deps,
        slice_runs,
        stores.clone(),
        frames,
    ));

    control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-wl-1", "r1"),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit wl1: {e}"));
    // 清空首轮 submit 记录，单独统计 run1 认领→执行→on_finish 终态落行全程的 LeaseStore acquire 资源键。
    spy_store.take_resources();

    wait_until("run1 完全完成且终态标记完结", Duration::from_secs(10), || {
        let c = control.clone();
        let s = stores.steer.clone();
        let q = cfg.queue.clone();
        async move {
            let st_ok = matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished && !st.running);
            let pend_none = matches!(s.session_pending_terminal_biz(&q, session).await, Ok(None));
            st_ok && pend_none
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let resources = spy_store.take_resources();
    let cross_guard_acq = resources
        .iter()
        .filter(|k| k.as_str() == format!("session:{session}"))
        .count();
    let write_ns_acq = resources
        .iter()
        .filter(|k| k.as_str() == format!("native-tx-write:{session}"))
        .count();
    assert_eq!(
        cross_guard_acq, 0,
        "M-P1-2：run 执行/终态落行阶段绝不申请 `session:{{id}}` 跨链 guard 锁（仅 submit 准入用一次）：{resources:?}"
    );
    assert!(
        write_ns_acq >= 2,
        "M-P1-2：transcript 与终态写应确实走了独立 `native-tx-write:{{id}}` 短锁：{resources:?}"
    );

    // 外部持有写短锁资源时，空闲会话 `submit` 不受影响（不报假 409），随后能正常跑完。
    let key = format!("native-tx-write:{session}");
    let ext_lease = spy_store
        .acquire(&key, "external-write-holder", Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("acquire ext write lock: {e}"))
        .unwrap_or_else(|| panic!("ext write lock granted"));
    let input_wl2 = run_input("biz-wl-2", "r2");
    let sub2 = control.submit(
        tenant,
        team,
        owner,
        session,
        &input_wl2,
        adk_core::OnConflict::Reject,
    );
    let sub2_res = tokio::time::timeout(Duration::from_millis(1500), sub2).await;
    assert!(
        matches!(&sub2_res, Ok(Ok(_))),
        "外部持有 native-tx-write 写短锁时 submit 不得报假 409：{sub2_res:?}"
    );
    let _ = sub2_res;
    spy_store
        .release(&ext_lease)
        .await
        .unwrap_or_else(|e| panic!("release ext lock: {e}"));

    wait_until("run2 完成", Duration::from_secs(10), || {
        let c = control.clone();
        async move {
            matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished && !st.running)
        }
    })
    .await;

    worker.shutdown(Duration::from_secs(5)).await;
    drop(control);
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mp1_5_user_turn_already_persisted_rules_cover_graph_checkpoint_window() {
    // 纯判据分支（复审 #1：精确相等 + base_event_count 基线过滤，无 contains、无跨轮误判）。
    let mut user_ev = Event::new("inv-att1");
    user_ev.invocation_id = "inv-att1".into();
    user_ev.author = "user".into();
    user_ev.llm_response.content = Some(Content::new("user").with_text("原始提问文本"));
    assert!(user_turn_already_persisted(
        std::slice::from_ref(&user_ev),
        None,
        "原始提问文本",
        0,
    ));
    assert!(!user_turn_already_persisted(
        std::slice::from_ref(&user_ev),
        None,
        "提问",
        0,
    ));
    assert!(!user_turn_already_persisted(
        &[Event::new("x"), {
            let mut e = user_ev.clone();
            e.llm_response.content = Some(Content::new("user").with_text("请不要继续"));
            e
        }],
        None,
        "继续",
        0,
    ));
    // base_event_count=1 跳过上一轮同文本行：基线后无本 run user 行 → false；基线后有 → true。
    let mut prev = user_ev.clone();
    prev.llm_response.content = Some(Content::new("user").with_text("继续"));
    assert!(!user_turn_already_persisted(
        std::slice::from_ref(&prev),
        None,
        "继续",
        1,
    ));
    let mut cur = prev.clone();
    cur.invocation_id = "inv-att2".into();
    assert!(user_turn_already_persisted(&[prev, cur], None, "继续", 1,));
    let mut other_user = user_ev.clone();
    other_user.llm_response.content = Some(Content::new("user").with_text("完全不同的后续消息"));
    assert!(!user_turn_already_persisted(
        &[user_ev.clone(), other_user],
        None,
        "原始提问文本",
        0,
    ));
    let mut steer_only = user_ev.clone();
    steer_only.actions.steering = Some(adk_core::SteeringMarker {
        steer_id: "st-1".into(),
        sequence: 1,
        sender: "u".into(),
    });
    assert!(!user_turn_already_persisted(
        &[steer_only],
        None,
        "原始提问文本",
        0,
    ));

    // 真实 DB 持久化 roundtrip 后的 Event 形状验证（模拟 attempt 1 user 已落库但 checkpoint 无 invocation）。
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg: NativeKernelConfig = simple_cfg();
    let stores = fx.stores().await;
    let (llm, models) = scripted_provider(vec![ScriptedResponse::text("done-mp15")]);
    let deps = fx.make_deps();
    let slice_runs = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
    let executor = Arc::new(NativeExecutor::new(
        cfg.clone(),
        deps,
        models,
        stores.clone(),
        slice_runs,
        fx.bus_for_node(),
    ));
    let worker = NativeWorker::spawn(&executor);
    let control = fx.node_control(&cfg, stores.clone());
    let prompt = "real-persisted-user-prompt-mp15";
    control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp15", prompt),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit mp15: {e}"));
    wait_until("mp15 run 完成", Duration::from_secs(8), || {
        let c = control.clone();
        async move { matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished) }
    })
    .await;
    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let s = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("get sess: {e}"));
    let events: Vec<Event> = s.events().all();
    // checkpoint 为 Graph/None 时 `invocation_id` 传 None，靠最后一条非 steer user 文本命中。
    assert!(
        user_turn_already_persisted(&events, None, prompt, 0),
        "真实 DB roundtrip user 行可被幂等判据识别"
    );
    assert_eq!(events.iter().filter(|e| e.author == "user").count(), 1);
    drop(llm);
    worker.shutdown(Duration::from_secs(5)).await;
    drop(control);
    fx.cleanup().await;
}

// M-P1-5 确定性故障注入回归（非概率撞窗）：在 attempt 1 的 user 行已落库、
// `set_checkpoint(Session)` 尚未写库的瞬间注入失败（模拟节点恰在此处崩溃），
// 使 DB checkpoint 停在非 `Session`（Graph/None）状态；恢复 attempt 2 必须判定 user 已落库、
// 发空 user turn 并被 `FencedSessionService` 跳过落库——最终非空非 steer user 事件恒 1 条。
struct FailSessionCheckpointOnce {
    inner: Arc<dyn DurableRunStore>,
    failed_once: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl DurableRunStore for FailSessionCheckpointOnce {
    async fn enqueue(&self, run: adk_core::NewRun) -> adk_core::Result<adk_core::Enqueued> {
        self.inner.enqueue(run).await
    }
    async fn claim(
        &self,
        q: &str,
        w: &str,
        ttl: Duration,
    ) -> adk_core::Result<Option<adk_core::ClaimedRun>> {
        self.inner.claim(q, w, ttl).await
    }
    async fn heartbeat(&self, r: &str, e: u64, ttl: Duration) -> adk_core::Result<bool> {
        self.inner.heartbeat(r, e, ttl).await
    }
    async fn set_checkpoint(
        &self,
        r: &str,
        e: u64,
        c: adk_core::RunCheckpointRef,
    ) -> adk_core::Result<()> {
        if matches!(c, adk_core::RunCheckpointRef::Session { .. })
            && !self
                .failed_once
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(adk_core::AdkError::new(
                adk_core::ErrorComponent::Server,
                adk_core::ErrorCategory::Unavailable,
                "test.crash_before_session_checkpoint",
                "injected crash after user persist before Session checkpoint",
            ));
        }
        self.inner.set_checkpoint(r, e, c).await
    }
    async fn wait(
        &self,
        r: &str,
        e: u64,
        u: Option<chrono::DateTime<chrono::Utc>>,
    ) -> adk_core::Result<()> {
        self.inner.wait(r, e, u).await
    }
    async fn wake(&self, r: &str) -> adk_core::Result<()> {
        self.inner.wake(r).await
    }
    async fn finish(
        &self,
        r: &str,
        e: u64,
        o: adk_core::RunOutcome,
    ) -> adk_core::Result<adk_core::RunRecord> {
        self.inner.finish(r, e, o).await
    }
    async fn request_cancel(&self, r: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(r).await
    }
    async fn get(&self, r: &str) -> adk_core::Result<Option<adk_core::RunRecord>> {
        self.inner.get(r).await
    }
    async fn list(&self, f: RunFilter) -> adk_core::Result<Vec<adk_core::RunRecord>> {
        self.inner.list(f).await
    }
    async fn prune(&self, t: chrono::DateTime<chrono::Utc>) -> adk_core::Result<u64> {
        self.inner.prune(t).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mp1_5_crash_between_user_persist_and_session_checkpoint_no_duplicate_user() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let mut cfg = simple_cfg();
    cfg.retry_initial = Duration::from_millis(50);
    cfg.max_attempts = 4;
    let stores = fx.stores().await;
    let (_, models) = scripted_provider(vec![
        ScriptedResponse::text("attempt-1-should-not-reach"),
        ScriptedResponse::text("attempt-2-final-ok"),
        ScriptedResponse::text("extra-scripted-line"),
    ]);
    let flaky_inner: Arc<dyn DurableRunStore> = Arc::new(FailSessionCheckpointOnce {
        inner: stores.inner_runs.clone(),
        failed_once: std::sync::atomic::AtomicBool::new(false),
    });
    let slice_runs = Arc::new(SliceRunStore::new(flaky_inner).with_lease_ttl(cfg.lease_ttl));
    let executor = Arc::new(NativeExecutor::new(
        cfg.clone(),
        fx.make_deps(),
        models,
        stores.clone(),
        slice_runs,
        fx.bus_for_node(),
    ));
    let worker = NativeWorker::spawn(&executor);
    let control = fx.node_control(&cfg, stores.clone());
    let prompt = "unique-mp15-prompt-exactly-once";
    control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp15-crash-win", prompt),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit mp15 crash: {e}"));

    wait_until("恢复 attempt 2 完成", Duration::from_secs(12), || {
        let c = control.clone();
        async move {
            let st_done = matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished);
            st_done
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let s = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("get sess: {e}"));
    let user_texts: Vec<String> = s
        .events()
        .all()
        .iter()
        .filter(|ev| ev.author == "user" && ev.actions.steering.is_none())
        .filter_map(|ev| {
            let t: String = ev
                .llm_response
                .content
                .as_ref()?
                .parts
                .iter()
                .filter_map(adk_core::Part::text)
                .collect::<Vec<_>>()
                .join("");
            (!t.trim().is_empty()).then_some(t)
        })
        .collect();
    let attempts = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string()),
        )
        .await
        .map(|v| v.first().map(|r| r.attempt).unwrap_or(0))
        .unwrap_or(0);
    assert_eq!(
        user_texts.len(),
        1,
        "checkpoint 未写即崩溃恢复后用户消息必须恰 1 条，不得重发：{user_texts:?} (attempts={attempts})"
    );
    assert!(
        user_texts[0].contains(prompt),
        "user 正文内容正确：{user_texts:?}"
    );
    let final_runs = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list final: {e}"));
    assert!(
        final_runs
            .iter()
            .any(|r| r.state == RunState::Completed && r.attempt >= 2),
        "确实发生了 attempt >= 2 的恢复并完成：{final_runs:?}"
    );

    worker.shutdown(Duration::from_secs(5)).await;
    drop(control);
    drop(executor);
    fx.cleanup().await;
}

// 复审 #1 M-P1-5 可证伪测试：上一轮刚完成过同文本 `"继续"`（会话最后一条非 steer user 就是 `"继续"`），
// 本 run 为同文本新 run 在写 user 行前的装配窗内崩溃（模拟 checkpoint 仍 None、`attempt` 变 2），
// 恢复 attempt 2 必须正常补发本 run 的 `"继续"`——绝不能被上一轮残留文本吞掉。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mp1_5_prior_same_text_user_turn_not_skipped_when_crash_before_user_write() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let (_, models) = scripted_provider(vec![
        ScriptedResponse::text("answer-for-first-continue"),
        ScriptedResponse::text("answer-for-second-continue"),
        ScriptedResponse::text("extra-answer"),
    ]);
    // 先无 worker 控制面入队第 1 轮，随后起 worker 跑完第 1 轮。
    let exec_control = fx.node_control(&cfg, stores.clone());
    exec_control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp15-prev", "继续"),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit prev: {e}"));
    let exec1 = Arc::new(NativeExecutor::new(
        cfg.clone(),
        fx.make_deps(),
        models.clone(),
        stores.clone(),
        Arc::new(SliceRunStore::new(stores.inner_runs.clone())),
        fx.bus_for_node(),
    ));
    let w1 = NativeWorker::spawn(&exec1);
    let q1 = cfg.queue.clone();
    wait_until("第 1 轮 run Completed", Duration::from_secs(10), || {
        let runs = stores.inner_runs.clone();
        let q1 = q1.clone();
        async move {
            runs.list(
                RunFilter::default()
                    .queue(q1)
                    .states([RunState::Completed])
                    .limit(32),
            )
            .await
            .map(|v| {
                v.iter().any(|r| {
                    r.input.get("run_id").and_then(|x| x.as_str()) == Some("biz-mp15-prev")
                })
            })
            .unwrap_or(false)
        }
    })
    .await;
    w1.shutdown(Duration::from_secs(5)).await;

    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let s1 = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("get s1: {e}"));
    let base_events_len = s1.events().all().len();

    // 第 2 轮同文本 `"继续"` 入队（无 worker 认领前修改行模拟第 1 次 attempt 装配窗崩溃）。
    exec_control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-mp15-second", "继续"),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit second: {e}"));
    let rows = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list rows: {e}"));
    let r2 = rows
        .iter()
        .find(|r| r.input.get("run_id").and_then(|x| x.as_str()) == Some("biz-mp15-second"))
        .unwrap_or_else(|| panic!("r2 row exists"));
    assert_eq!(
        r2.input.get("base_event_count").and_then(|v| v.as_u64()),
        Some(base_events_len as u64),
        "入队写入的 base_event_count 等于当时会话事件基线"
    );
    let pool = stores.steer.sqlite_pool().unwrap_or_else(|| panic!("pool"));
    sqlx::query("UPDATE adk_runs SET attempt = 1, checkpoint = NULL WHERE run_id = $1")
        .bind(&r2.run_id)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("simulate pre-user crash row: {e}"));

    // 现在启动恢复 worker（认领后 attempt 变为 2，checkpoint 为 None 非 Session）。
    let exec2 = Arc::new(NativeExecutor::new(
        cfg.clone(),
        fx.make_deps(),
        models,
        stores.clone(),
        Arc::new(SliceRunStore::new(stores.inner_runs.clone())),
        fx.bus_for_node(),
    ));
    let w2 = NativeWorker::spawn(&exec2);
    wait_until("第 2 轮恢复 Completed", Duration::from_secs(12), || {
        let runs = stores.inner_runs.clone();
        let id = r2.run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;

    let s2 = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("get s2: {e}"));
    let continue_texts = s2
        .events()
        .all()
        .iter()
        .filter(|ev| {
            ev.author == "user"
                && ev.actions.steering.is_none()
                && ev.llm_response.content.as_ref().is_some_and(|c| {
                    c.parts
                        .iter()
                        .filter_map(adk_core::Part::text)
                        .collect::<String>()
                        .trim()
                        == "继续"
                })
        })
        .count();
    assert_eq!(
        continue_texts, 2,
        "上一轮残留的同文本 `继续` 绝不能冒充本 run 已落库——恢复后应有 2 条独立 user 气泡，实际 {continue_texts}"
    );
    let r2_final = stores
        .inner_runs
        .get(&r2.run_id)
        .await
        .unwrap_or_else(|e| panic!("get r2 final: {e}"))
        .unwrap_or_else(|| panic!("r2 final missing"));
    assert!(
        r2_final.attempt >= 2,
        "确实以恢复 attempt 运行完成：attempt={}",
        r2_final.attempt
    );

    w2.shutdown(Duration::from_secs(5)).await;
    drop(exec2);
    drop(exec1);
    drop(exec_control);
    fx.cleanup().await;
}
