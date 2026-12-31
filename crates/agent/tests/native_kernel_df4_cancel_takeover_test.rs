//! DF-4 回归锁（QA P2-D R2）：接管 attempt 必须消费 DB `cancel_requested`
//! （集群批次 2 设计：取消优先于恢复执行）。
//!
//! 缺陷复现形态：node-1 在飞 run 被 kill -9 → 幸存节点 POST cancel（DB
//! `cancel_requested=true` 落库）→ 租约到期 node-3 接管 attempt 2（内存取消
//! 令牌全新起步）→ 泵流每 ~150ms 才回读 DB，快速恢复 run（流 <150ms）漏检 →
//! 用户已请求取消的 run 完整跑完落 `Completed` 并上传检查点。
//!
//! 修复锚（executor `run_attempt` 起始）：claim 记录上的 `cancel_requested`
//! 先于一切副作用（会话准备/亲和回队/工作区租约/物化/恢复重放/模型调用）被
//! 消费 → 直接取消收口（唯一 `RunInterrupted` 终态，与泵流取消分支同形）。
//!
//! 用例：
//! ① 确定性 executor 面：接管 + `cancel_requested` 预落库 → `cancelled` 指令
//!    → Cancelled 终态，零工作区调用（零检查点/零物化）、零模型调用；
//! ② 阴性对照：同一接管形态无取消 → 正常接管执行完成（修复不误伤恢复面）；
//! ③ 端到端 worker 面：真 worker 在飞被 abort（崩溃）→ 他节点 cancel →
//!    node-3 worker 接管 → Cancelled + 恰 1 帧 RunInterrupted + node-3 零模型调用。
#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{DurableRunStore, LeaseStore, Llm, NewRun, RunOutcome, RunState};
use adk_server::background::{WorkflowExecutor, WorkflowState};
use agent::native_kernel::{
    NATIVE_TARGET, NativeExecutor, NativeModelProvider, SliceRunStore, native_directive_kind,
};
use agent::{AgentDeps, RunWorkspace};
use harness::*;
use tokio_util::sync::CancellationToken;
use util::AppResult;
use uuid::Uuid;

/// 可编程 fake `RunWorkspace`（P2-C 同形）：全部调用序记录（acquire/finish/upload
/// ——DF-4 断言「零工作区调用=零物化/零检查点」）。
struct FakeWorkspace {
    calls: Mutex<Vec<&'static str>>,
}

impl FakeWorkspace {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait::async_trait]
impl RunWorkspace for FakeWorkspace {
    async fn acquire(&self, _session_id: &str, _cancel: CancellationToken) -> AppResult<()> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("acquire");
        Ok(())
    }

    async fn finish(&self, _session_id: &str, _run_label: &str) {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("finish");
    }

    fn release(&self, _session_id: &str) {}

    async fn upload_checkpoint(
        &self,
        _session_id: &str,
        _run_id: &str,
        _lease_epoch: u64,
    ) -> AppResult<()> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("upload");
        Ok(())
    }
}

struct Rig {
    executor: Arc<NativeExecutor>,
    slice_runs: Arc<SliceRunStore>,
    queue: String,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    llm: Arc<adk_model::ScriptedLlm>,
    fx: ClusterFixture,
}

async fn rig(
    self_node: &str,
    workspace: Arc<FakeWorkspace>,
    lease_store: Option<Arc<dyn LeaseStore>>,
) -> Rig {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let (llm, provider) = scripted_provider(vec![adk_model::ScriptedResponse::text("df4-ok")]);
    let mut cfg = simple_cfg();
    cfg.node_identity = Some(self_node.to_string());
    cfg.poll_interval = Duration::from_millis(25);
    let stores = fx.stores().await;
    let slice_runs =
        Arc::new(SliceRunStore::new(stores.inner_runs.clone()).with_lease_ttl(cfg.lease_ttl));
    let base = fx.make_deps_with_lease_store(lease_store, None);
    let deps = Arc::new(AgentDeps {
        db: base.db.clone(),
        transcript: base.transcript.clone(),
        sessions: base.sessions.clone(),
        resolver: base.resolver.clone(),
        tools: base.tools.clone(),
        attachments: base.attachments.clone(),
        governor: base.governor.clone(),
        approvals: base.approvals.clone(),
        lease_store: base.lease_store.clone(),
        approval_timeout: base.approval_timeout,
        window_slot: base.window_slot.clone(),
        board: base.board.clone(),
        subagent: base.subagent.clone(),
        durable_runs: base.durable_runs.clone(),
        memory: base.memory.clone(),
        audit: base.audit.clone(),
        workspace: Some(workspace as Arc<dyn RunWorkspace>),
    });
    let executor = Arc::new(NativeExecutor::new(
        cfg.clone(),
        deps,
        provider,
        stores.clone(),
        slice_runs.clone(),
        fx.bus_for_node(),
    ));
    Rig {
        executor,
        slice_runs,
        queue: cfg.queue.clone(),
        tenant,
        owner,
        session,
        llm,
        fx,
    }
}

async fn enqueue_run(rig: &Rig, biz: &str) -> String {
    let new = NewRun::new(
        rig.queue.clone(),
        rig.tenant.to_string(),
        rig.owner.to_string(),
        NATIVE_TARGET,
        serde_json::json!({
            "run_id": biz,
            "trace_id": format!("trace-{biz}"),
            "messages": [{"role": "user", "text": "DF4"}],
        }),
    )
    .with_session_id(rig.session.to_string());
    let enq = rig
        .slice_runs
        .enqueue(new)
        .await
        .unwrap_or_else(|e| panic!("enqueue: {e}"));
    enq.record()
        .unwrap_or_else(|| panic!("enqueue 记录缺失"))
        .run_id
        .clone()
}

async fn claim_with_ttl(rig: &Rig, worker: &str, ttl: Duration) -> (adk_core::RunRecord, u64) {
    let claimed = rig
        .slice_runs
        .claim(&rig.queue, worker, ttl)
        .await
        .unwrap_or_else(|e| panic!("claim: {e}"))
        .unwrap_or_else(|| panic!("run 应可被 claim（worker={worker}）"));
    (claimed.record.clone(), claimed.epoch)
}

async fn execute(rig: &Rig, run_id: &str) -> Result<serde_json::Value, String> {
    let fut = rig.executor.execute_durable(
        NATIVE_TARGET,
        WorkflowState::new(),
        adk_server::background::WorkflowRunContext::detached(
            run_id.to_string(),
            CancellationToken::new(),
        ),
    );
    match tokio::time::timeout(Duration::from_secs(30), fut).await {
        Ok(r) => r,
        Err(_) => panic!("execute_durable 30s 未决（await 挂死）"),
    }
}

/// 模拟框架 worker 的收尾（`runs.finish` 翻译 directive 面）。
async fn worker_finish(
    rig: &Rig,
    run_id: &str,
    epoch: u64,
    out: &serde_json::Value,
) -> adk_core::RunRecord {
    rig.slice_runs
        .finish(run_id, epoch, RunOutcome::Completed(out.clone()))
        .await
        .unwrap_or_else(|e| panic!("worker finish: {e}"))
}

/// 接管形态预置：node-1 claim（短 TTL）→ 幸存节点 request_cancel（Running 行
/// 落 cancel_requested 标记）→ 租约到期 → node-3 claim（attempt 2，epoch+1，
/// claim 记录带 cancel_requested=true）。返回 (record, epoch)。
async fn takeover_after_crash_with_cancel(rig: &Rig) -> (adk_core::RunRecord, u64) {
    let run_id = enqueue_run(rig, "biz-df4").await;
    let (first, first_epoch) =
        claim_with_ttl(rig, "worker-node-1", Duration::from_millis(120)).await;
    assert_eq!(first.attempt, 1, "首次 claim attempt=1");
    assert!(!first.cancel_requested, "入队 run 初始无取消标记");

    // 幸存节点 POST cancel：Running 行只置 cancel_requested（不直接终态），
    // 等接管节点消费（QA P2-D R2 现场：attempt 1 / lease_epoch 75 行）。
    rig.slice_runs
        .request_cancel(&run_id)
        .await
        .unwrap_or_else(|e| panic!("request_cancel: {e}"));
    let after_cancel = rig
        .slice_runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(
        after_cancel.state,
        RunState::Running,
        "Running 行取消仅打标"
    );
    assert!(after_cancel.cancel_requested, "cancel_requested 必须落库");
    assert_eq!(after_cancel.lease_epoch, first_epoch, "取消不改 epoch");

    // node-1 已死（不 finish 不续租）→ 租约到期。
    tokio::time::sleep(Duration::from_millis(220)).await;
    let (second, second_epoch) =
        claim_with_ttl(rig, "worker-node-3", Duration::from_secs(60)).await;
    assert_eq!(second.run_id, run_id, "同一 run 被接管");
    assert_eq!(
        (second.attempt, second_epoch),
        (2, first_epoch + 1),
        "过期租约接管：attempt+1、epoch+1"
    );
    assert!(
        second.cancel_requested,
        "接管 claim 记录必须携带 DB cancel_requested=true（DF-4 缺陷触发面）"
    );
    (second, second_epoch)
}

/// ① DF-4 主回归：接管 attempt 起始消费 `cancel_requested` → 直接取消收口，
/// 零工作区调用（零物化/零检查点）、零模型调用、零 side effects；终态 Cancelled。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn df4_takeover_attempt_consumes_cancel_requested_cancels_without_execution() {
    let node = Uuid::now_v7().to_string();
    let fake = Arc::new(FakeWorkspace::new());
    let rig = rig(
        &node,
        Arc::clone(&fake),
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
    )
    .await;
    let (record, epoch) = takeover_after_crash_with_cancel(&rig).await;

    // 接管 attempt 的进程内取消令牌是全新的（跨节点/跨进程，无内存旗标）。
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("execute: {e}"));
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("cancelled"),
        "预落库 cancel_requested 必须在 attempt 起始被消费为取消指令：{out}"
    );
    assert!(
        fake.calls().is_empty(),
        "未执行即取消：零工作区调用（零物化/零检查点上传），实际 {:?}",
        fake.calls()
    );
    assert!(
        rig.llm.requests().is_empty(),
        "取消的接管 attempt 不得发起任何模型调用，实际 {} 次",
        rig.llm.requests().len()
    );

    let finished = worker_finish(&rig, &record.run_id, epoch, &out).await;
    assert_eq!(finished.state, RunState::Cancelled, "终态必须是 Cancelled");
    assert!(
        finished.lease_owner.is_none(),
        "取消收口后租约必须释放（无孤儿租约）"
    );
    rig.fx.cleanup().await;
}

/// ② 阴性对照：同一接管形态（无取消）→ 正常接管执行完成（修复不误伤恢复面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn df4_takeover_without_cancel_still_executes_and_completes() {
    let node = Uuid::now_v7().to_string();
    let fake = Arc::new(FakeWorkspace::new());
    let rig = rig(
        &node,
        Arc::clone(&fake),
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
    )
    .await;
    let run_id = enqueue_run(&rig, "biz-df4-control").await;
    let (first, _e1) = claim_with_ttl(&rig, "worker-node-1", Duration::from_millis(120)).await;
    assert!(!first.cancel_requested);
    tokio::time::sleep(Duration::from_millis(220)).await;
    let (second, epoch) = claim_with_ttl(&rig, "worker-node-3", Duration::from_secs(60)).await;
    assert_eq!(
        (second.attempt, second.cancel_requested),
        (2, false),
        "无取消的接管：attempt 2 且无取消标记"
    );

    let out = execute(&rig, &run_id)
        .await
        .unwrap_or_else(|e| panic!("execute: {e}"));
    assert_eq!(
        native_directive_kind(&out),
        None,
        "无取消接管应正常完成（非 directive）：{out}"
    );
    assert_eq!(
        rig.llm.requests().len(),
        1,
        "无取消接管必须真实执行模型调用（恰 1 次）"
    );
    assert_eq!(
        fake.calls(),
        vec!["acquire", "finish", "upload"],
        "正常接管终态序不变（acquire→finish→upload）"
    );
    let finished = worker_finish(&rig, &run_id, epoch, &out).await;
    assert_eq!(
        finished.state,
        RunState::Completed,
        "无取消接管终态 Completed"
    );
    rig.fx.cleanup().await;
}

/// 端到端慢流假模型（node-1 在飞被 abort 前保持 Running）。
struct SlowStreamLlm {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Llm for SlowStreamLlm {
    fn name(&self) -> &str {
        "df4-slow-stream"
    }

    async fn generate_content(
        &self,
        _req: adk_core::LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<adk_core::LlmResponseStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

/// ③ 端到端（worker 面）：node-1 在飞 run 被硬中断（abort=kill -9）→ 幸存节点
/// cancel（DB cancel_requested 落库）→ node-3 worker 租约到期接管 attempt 2 →
/// 直接 Cancelled：恰 1 帧 RunInterrupted、零 RunFinished/RunError、node-3 零
/// 模型调用（修复前此处落 Completed + RunFinished）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn df4_worker_takeover_after_crash_consumes_cancel_requested_terminal_interrupted() {
    let fx = ClusterFixture::new(build_registry(Vec::new())).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let slow = Arc::new(SlowStreamLlm {
        calls: AtomicUsize::new(0),
    });
    let models_a: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(slow as Arc<dyn Llm>));
    let cfg = agent::native_kernel::NativeKernelConfig {
        lease_ttl: Duration::from_millis(900),
        poll_interval: Duration::from_millis(30),
        max_attempts: 5,
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models_a, true, None);
    let control_b = fx.node_control(&cfg, stores_b.clone());
    let mut bus_rx = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let sub = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-df4-e2e", "接管取消"),
            adk_core::OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    // node-1 真在飞（Running + 已发首帧）后硬中断（kill -9 等价：abort 不写终态）。
    let first = tokio::time::timeout(Duration::from_secs(5), bus_rx.recv())
        .await
        .ok()
        .flatten();
    assert!(first.is_some(), "node-1 在飞应已有实时帧");
    let before_crash = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(before_crash.state, RunState::Running, "崩溃前 node-1 在飞");
    let old_epoch = before_crash.lease_epoch;
    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }

    // 幸存节点 POST cancel：Running 行只置 cancel_requested（不终态）。
    let fired = control_b
        .cancel(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert!(fired, "跨节点 cancel 必须命中在飞 run");
    let after_cancel = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(
        after_cancel.state,
        RunState::Running,
        "取消仅在 Running 行打标"
    );
    assert!(after_cancel.cancel_requested, "cancel_requested 必须落库");

    // node-3 上线接管：租约到期后 claim attempt 2（全新进程内取消令牌）。
    let (llm_b, provider_b) = scripted_provider(vec![adk_model::ScriptedResponse::text(
        "df4-should-not-run",
    )]);
    let node_b = fx.spawn_node(&cfg, stores_b.clone(), provider_b, true, None);
    let events = collect_until_terminal(&mut bus_rx, Duration::from_secs(15)).await;
    let interrupted = events
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunInterrupted { .. }))
        .count();
    let finished = events
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunFinished { .. }))
        .count();
    let errors = events
        .iter()
        .filter(|e| matches!(e, wire::SseEvent::RunError { .. }))
        .count();
    assert_eq!(
        interrupted, 1,
        "接管取消必须恰 1 帧 RunInterrupted：{events:?}"
    );
    assert_eq!(
        finished, 0,
        "接管取消不得发 RunFinished（DF-4 原缺陷）：{events:?}"
    );
    assert_eq!(errors, 0, "接管取消不得发 RunError：{events:?}");
    assert!(
        llm_b.requests().is_empty(),
        "node-3 接管的 attempt 不得发起任何模型调用，实际 {} 次",
        llm_b.requests().len()
    );

    let rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(rec.state, RunState::Cancelled, "终态必须 Cancelled");
    assert_eq!(rec.attempt, 2, "接管 attempt=2（首轮 node-1，次轮 node-3）");
    assert!(rec.lease_epoch > old_epoch, "接管必须换 epoch 围栏");
    assert!(rec.lease_owner.is_none(), "取消收口后租约必须释放");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    if let Some(w) = node_b.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
