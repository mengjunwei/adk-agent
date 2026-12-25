//! P1 H-2（approve 幂等/对账/无关 Running 隔离/deny）与 M-1（park 前 cancel）/ M-2（run_timeout、
//! EXHAUST 并发 sweep 幂等）测试。全离线假模型。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    ApprovalScope, ClaimedRun, Content, DurableRunStore, Enqueued, ErrorCategory, ErrorComponent,
    Event, Llm, LlmRequest, LlmResponseStream, NewRun, OnConflict, RunCheckpointRef, RunFilter,
    RunOutcome, RunRecord, RunState, SessionId, ToolApproval, ToolConfirmationRequest, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::{
    NATIVE_EXHAUST_ERROR_PREFIX, NativeControlPlane, NativeKernelConfig, NativeStores,
    SliceRunStore, park_directive_payload,
};
use futures::StreamExt;
use harness::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

async fn collect_runner<S>(stream: S) -> (Vec<Event>, Vec<String>)
where
    S: futures::Stream<Item = adk_core::Result<Event>> + Unpin,
{
    let mut events = Vec::new();
    let mut errors = Vec::new();
    futures::pin_mut!(stream);
    while let Some(item) = stream.next().await {
        match item {
            Ok(e) => events.push(e),
            Err(e) => errors.push(format!("{} {}", e.code, e.message)),
        }
    }
    (events, errors)
}

fn approval_rc(store: Arc<dyn adk_core::ApprovalStore>) -> adk_core::RunConfig {
    adk_core::RunConfig {
        approval_store: Some(store),
        tool_confirmation_handler: None,
        deny_on_confirmation_timeout: false,
        ..adk_core::RunConfig::default()
    }
}

async fn insert_parked(
    stores: &NativeStores,
    queue: &str,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    fps: Vec<String>,
    concurrency: Option<String>,
) -> String {
    let raw = &stores.inner_runs;
    let mut nb = NewRun::new(
        queue,
        tenant.to_string(),
        owner.to_string(),
        agent::native_kernel::NATIVE_TARGET,
        serde_json::json!({"run_id": Uuid::now_v7().to_string(), "text": "parked"}),
    )
    .with_session_id(session.to_string())
    .with_max_attempts(5);
    if let Some(k) = concurrency {
        nb = nb.with_concurrency_key(k, OnConflict::Enqueue);
    }
    let created = match raw.enqueue(nb).await.unwrap_or_else(|e| panic!("enq: {e}")) {
        Enqueued::Created(r) => r,
        other => panic!("expected Created: {other:?}"),
    };
    let claimed = raw
        .claim(queue, "setup", Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("claim: {e}"))
        .unwrap_or_else(|| panic!("claim none"));
    assert_eq!(claimed.record.run_id, created.run_id);
    let epoch = claimed.epoch;
    raw.set_checkpoint(
        &created.run_id,
        epoch,
        RunCheckpointRef::AwaitingApproval {
            session_id: session.to_string(),
            invocation_id: None,
            fingerprints: fps,
            expires_at: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("cp: {e}"));
    raw.wait(&created.run_id, epoch, None)
        .await
        .unwrap_or_else(|e| panic!("wait: {e}"));
    created.run_id
}

async fn decision_rows(stores: &NativeStores, fp: &str) -> i64 {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM adk_approval_decisions WHERE fingerprint = $1",
    )
    .bind(fp)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("count: {e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_repeated_approve_after_consumption_leaves_no_row_and_next_call_still_holds() {
    let calls = Arc::new(AtomicUsize::new(0));
    let toolset = build_registry(vec![Arc::new(CountedApprovalTool {
        name: "danger".into(),
        require_confirm: true,
        calls: Arc::clone(&calls),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let control = fx.node_control(&cfg, stores.clone());
    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());

    let args = serde_json::json!({"amount": 100});
    let model1 = Arc::new(ScriptedLlm::new(
        "h2-m1",
        vec![
            ScriptedResponse::function_call("danger", args.clone()),
            ScriptedResponse::text("approved-executed"),
        ],
    ));
    // 单工具集构建 Runner（直接手工建 LlmAgent 更直接）。
    let reg = build_registry(vec![Arc::new(CountedApprovalTool {
        name: "danger".into(),
        require_confirm: true,
        calls: Arc::clone(&calls),
    })]);
    // 上面 toolset 与 reg 等价工具；用 reg 构建 Runner（共享 calls 计数器）。
    let sessions = fx.make_deps().sessions.clone();
    let runner1 = build_gov(
        sessions.clone(),
        tenant,
        model1.clone() as Arc<dyn Llm>,
        reg.clone(),
    );
    let rc = approval_rc(stores.approvals.clone());
    let (ev1, errs1) = collect_runner(
        runner1
            .run_with_config(
                UserId::try_from(owner.to_string().as_str()).unwrap_or_else(|e| panic!("u: {e}")),
                SessionId::try_from(session.to_string().as_str())
                    .unwrap_or_else(|e| panic!("s: {e}")),
                Content::new("user").with_text("do it"),
                Some(rc.clone()),
            )
            .await
            .unwrap_or_else(|e| panic!("run1: {}", e.message)),
    )
    .await;
    assert!(errs1.is_empty(), "turn1 无错误：{errs1:?}");
    let fp = ev1
        .iter()
        .find_map(|e| {
            e.actions
                .tool_confirmation
                .as_ref()
                .map(|r| r.fingerprint())
        })
        .unwrap_or_else(|| panic!("turn1 应有 tool_confirmation 事件"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(decision_rows(&stores, &fp).await == 0);

    // 第 1 次 approve（走 control.approve 决定 + wake）。
    let parked_id = insert_parked(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        session,
        vec![fp.clone()],
        Some(format!("h2-p1-{}", Uuid::now_v7().simple())),
    )
    .await;
    assert!(
        control
            .approve(&scope, &fp, ToolApproval::approve())
            .await
            .unwrap_or_else(|e| panic!("approve1: {e}"))
    );
    assert_eq!(decision_rows(&stores, &fp).await, 1);

    // 模拟框架 worker 恢复执行：空 turn 调 governed Runner → 消费决定并执行获批工具一次。
    let (ev2, errs2) = collect_runner(
        runner1
            .run_with_config(
                UserId::try_from(owner.to_string().as_str()).unwrap_or_else(|e| panic!("u: {e}")),
                SessionId::try_from(session.to_string().as_str())
                    .unwrap_or_else(|e| panic!("s: {e}")),
                Content::new("user"),
                Some(rc.clone()),
            )
            .await
            .unwrap_or_else(|e| panic!("run2: {}", e.message)),
    )
    .await;
    let _ = ev2;
    assert!(errs2.is_empty(), "恢复轮无错误：{errs2:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "获批工具执行一次");
    assert_eq!(
        decision_rows(&stores, &fp).await,
        0,
        "take_approval 已消费删除 decision 行"
    );
    stores
        .inner_runs
        .request_cancel(&parked_id)
        .await
        .unwrap_or_else(|e| panic!("cancel parked: {e}"));

    // 第 2 次迟到/双击 approve（同指纹）→ 必须幂等 no-op，绝不重建 decision 行！
    let again = control
        .approve(&scope, &fp, ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("approve2: {e}"));
    assert!(!again, "无 pending 的迟到 approve 返回 false");
    assert_eq!(
        decision_rows(&stores, &fp).await,
        0,
        "H-2 核心：重发 approve 后 adk_approval_decisions 无残留行"
    );

    // 同会话后续同工具同参数调用：必须仍然触发 hold（不免审、不执行）。
    let model3 = Arc::new(ScriptedLlm::new(
        "h2-m3",
        vec![ScriptedResponse::function_call("danger", args.clone())],
    ));
    let runner3 = build_gov(sessions, tenant, model3 as Arc<dyn Llm>, reg);
    let (ev3, errs3) = collect_runner(
        runner3
            .run_with_config(
                UserId::try_from(owner.to_string().as_str()).unwrap_or_else(|e| panic!("u: {e}")),
                SessionId::try_from(session.to_string().as_str())
                    .unwrap_or_else(|e| panic!("s: {e}")),
                Content::new("user").with_text("same call again"),
                Some(rc),
            )
            .await
            .unwrap_or_else(|e| panic!("run3: {}", e.message)),
    )
    .await;
    assert!(errs3.is_empty(), "turn3 无错误：{errs3:?}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "后续同参调用未被残留决定免审执行"
    );
    assert!(
        ev3.iter().any(|e| e.actions.tool_confirmation.is_some()),
        "后续同参调用重新触发 hold 审批"
    );

    fx.cleanup().await;
}

fn build_gov(
    sessions: Arc<session_store::DbSessionService>,
    tenant: Uuid,
    model: Arc<dyn Llm>,
    toolset: Arc<dyn adk_core::Toolset>,
) -> Arc<adk_runner::Runner> {
    let agent = adk_agent::LlmAgentBuilder::new("root")
        .model(model)
        .instruction("H-2 governed agent")
        .toolset(toolset)
        .build()
        .unwrap_or_else(|e| panic!("agent: {}", e.message));
    Arc::new(
        adk_runner::Runner::builder()
            .app_name(tenant.to_string())
            .agent(Arc::new(agent))
            .session_service(sessions as Arc<dyn adk_session::SessionService>)
            .run_config(adk_core::RunConfig::default())
            .build()
            .unwrap_or_else(|e| panic!("runner: {}", e.message)),
    )
}

/// fail-once wake 故障注入包装（H-2 decide 成功但 wake 失败对账测试）。
struct FailWakeOnce {
    inner: Arc<dyn DurableRunStore>,
    fail_once: AtomicBool,
}

#[async_trait::async_trait]
impl DurableRunStore for FailWakeOnce {
    async fn enqueue(&self, run: NewRun) -> adk_core::Result<Enqueued> {
        self.inner.enqueue(run).await
    }
    async fn claim(&self, q: &str, w: &str, ttl: Duration) -> adk_core::Result<Option<ClaimedRun>> {
        self.inner.claim(q, w, ttl).await
    }
    async fn heartbeat(&self, r: &str, e: u64, ttl: Duration) -> adk_core::Result<bool> {
        self.inner.heartbeat(r, e, ttl).await
    }
    async fn set_checkpoint(&self, r: &str, e: u64, c: RunCheckpointRef) -> adk_core::Result<()> {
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
        if self.fail_once.swap(false, Ordering::SeqCst) {
            return Err(adk_core::AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Unavailable,
                "test.injected_wake_failure",
                "injected wake failure".to_string(),
            ));
        }
        self.inner.wake(r).await
    }
    async fn finish(&self, r: &str, e: u64, o: RunOutcome) -> adk_core::Result<RunRecord> {
        self.inner.finish(r, e, o).await
    }
    async fn request_cancel(&self, r: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(r).await
    }
    async fn get(&self, r: &str) -> adk_core::Result<Option<RunRecord>> {
        self.inner.get(r).await
    }
    async fn list(&self, f: RunFilter) -> adk_core::Result<Vec<RunRecord>> {
        self.inner.list(f).await
    }
    async fn prune(&self, t: chrono::DateTime<chrono::Utc>) -> adk_core::Result<u64> {
        self.inner.prune(t).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_decide_ok_wake_failed_reconcile_converges_and_retry_is_safe() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());
    let fingerprint = "fp-wake-fail-1".to_string();
    let req = ToolConfirmationRequest {
        tool_name: "danger".into(),
        function_call_id: Some("call-1".into()),
        args: serde_json::json!({}),
        origin: None,
        acting: None,
        evidence: Vec::new(),
    };
    // 直接以 fingerprint 键登记 pending（fingerprint 由 record_pending_keyed 精确指定）：
    stores
        .approvals
        .record_pending_keyed(&scope, &fingerprint, &req)
        .await
        .unwrap_or_else(|e| panic!("rec pending: {e}"));
    let parked_id = insert_parked(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        session,
        vec![fingerprint.clone()],
        None,
    )
    .await;

    let flaky_runs = Arc::new(SliceRunStore::new(Arc::new(FailWakeOnce {
        inner: stores.inner_runs.clone(),
        fail_once: AtomicBool::new(true),
    })));
    let control_flaky = Arc::new(NativeControlPlane::new(
        cfg.clone(),
        fx.make_deps(),
        flaky_runs,
        stores.clone(),
        fx.bus_for_node(),
    ));

    // decide 成功但首次 wake 注入失败 → 返回 Err 明确告知，行仍停在 Waiting(not_before=NULL)。
    let r1 = control_flaky
        .approve(&scope, &fingerprint, ToolApproval::approve())
        .await;
    assert!(r1.is_err(), "wake 失败 approve 返回 Err：{r1:?}");
    assert!(
        stores
            .approvals
            .has_decision(&scope, &fingerprint)
            .await
            .unwrap_or(false),
        "decision 已落库"
    );
    let rec_wait = stores
        .inner_runs
        .get(&parked_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("row"));
    assert_eq!(rec_wait.state, RunState::Waiting);
    assert!(rec_wait.not_before.is_none(), "wake 失败所以仍处无限期等待");

    // 对账 sweep 补 wake 收敛：行进入可立即认领状态（not_before Some）；重复对账返回 0 幂等。
    let n = control_flaky
        .reconcile_approved_waits()
        .await
        .unwrap_or_else(|e| panic!("reconcile: {e}"));
    assert_eq!(n, 1, "对账补唤醒 1 行");
    let rec_after = stores
        .inner_runs
        .get(&parked_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("row"));
    assert!(
        rec_after.not_before.is_some(),
        "对账 wake 后 not_before 已到期可认领"
    );
    let n2 = control_flaky
        .reconcile_approved_waits()
        .await
        .unwrap_or_else(|e| panic!("reconcile2: {e}"));
    assert_eq!(n2, 0, "重复对账幂等不重复 wake");

    // 重试 approve 也不重复写 decision：把行复位为 pending 再测重复 decide 边界——
    // 此处直接模拟迟到 approve（此时 row 已非无限期 Waiting 且 pending 已清）→ Ok(false) 不动决定表。
    let retry = control_flaky
        .approve(&scope, &fingerprint, ToolApproval::approve())
        .await
        .unwrap_or_else(|e| panic!("retry approve: {e}"));
    assert!(!retry);
    assert_eq!(
        decision_rows(&stores, &fingerprint).await,
        1,
        "重试未产生多余/重复 decision 写入"
    );
    // 消费掉决定清理。
    let _ = stores.approvals.take_approval(&scope, &fingerprint).await;
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_unrelated_running_run_not_woken_and_deny_executes_zero_tool() {
    let calls = Arc::new(AtomicUsize::new(0));
    let toolset = build_registry(vec![Arc::new(CountedApprovalTool {
        name: "danger".into(),
        require_confirm: true,
        calls: Arc::clone(&calls),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let control = fx.node_control(&cfg, stores.clone());
    let scope = ApprovalScope::new(tenant.to_string(), owner.to_string(), session.to_string());

    // 同会话两行（不共享 concurrency_key 以便测试共存场景）：R_target 挂起等 fp，R_other Running Session checkpoint。
    let target_fp = "fp-target-held".to_string();
    let req = ToolConfirmationRequest {
        tool_name: "danger".into(),
        function_call_id: Some("call-target".into()),
        args: serde_json::json!({"amount": 7}),
        origin: None,
        acting: None,
        evidence: Vec::new(),
    };
    stores
        .approvals
        .record_pending_keyed(&scope, &target_fp, &req)
        .await
        .unwrap_or_else(|e| panic!("rec: {e}"));
    let r_target = insert_parked(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        session,
        vec![target_fp.clone()],
        None,
    )
    .await;

    // R_other Running（raw enqueue + claim）。
    let nb2 = NewRun::new(
        cfg.queue.clone(),
        tenant.to_string(),
        owner.to_string(),
        agent::native_kernel::NATIVE_TARGET,
        serde_json::json!({"run_id":"other-biz","text":"other"}),
    )
    .with_session_id(session.to_string())
    .with_max_attempts(5);
    let other_id = match stores
        .inner_runs
        .enqueue(nb2)
        .await
        .unwrap_or_else(|e| panic!("enq2: {e}"))
    {
        Enqueued::Created(r) => r.run_id,
        _ => panic!("expected Created"),
    };
    let c2 = stores
        .inner_runs
        .claim(&cfg.queue, "w-other", Duration::from_secs(30))
        .await
        .unwrap_or_else(|e| panic!("claim2: {e}"))
        .unwrap_or_else(|| panic!("c2 none"));
    assert_eq!(
        c2.record.run_id, other_id,
        "R_target 处 Waiting(not_before=NULL) 不可领，claim 领到 R_other"
    );
    stores
        .inner_runs
        .set_checkpoint(
            &other_id,
            c2.epoch,
            RunCheckpointRef::Session {
                session_id: session.to_string(),
                invocation_id: Some("inv-other".into()),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("other cp: {e}"));
    let other_rec = stores
        .inner_runs
        .get(&other_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("other"));
    assert_eq!(other_rec.state, RunState::Running);
    assert!(!other_rec.wake_pending);

    // approve 目标指纹 → 只唤醒 checkpoint 匹配的目标；无关 Running R_other 的 wake_pending 仍 false。
    // 若目标不是 insert_parked 返回的 r_target 所在 Waiting 行（被额外 claim 动过），校验含 target_fp 的 Waiting 行：
    let _ = r_target;
    assert!(
        control
            .approve(&scope, &target_fp, ToolApproval::approve())
            .await
            .unwrap_or_else(|e| panic!("approve: {e}"))
    );
    let other_after = stores
        .inner_runs
        .get(&other_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("other"));
    assert!(
        !other_after.wake_pending,
        "无关 Running run 绝不被旧指纹 wake 污染 wake_pending"
    );

    // deny 路径：真实 governed Runner hold → approve deny → resume → 工具 0 执行且决定被消费。
    let deny_calls = Arc::new(AtomicUsize::new(0));
    let dtoolset = build_registry(vec![Arc::new(CountedApprovalTool {
        name: "transfer".into(),
        require_confirm: true,
        calls: Arc::clone(&deny_calls),
    })]);
    let (t2, _, u2) = fx.add_tenant().await;
    let s2 = fx.session(t2, u2).await;
    let scope2 = ApprovalScope::new(t2.to_string(), u2.to_string(), s2.to_string());
    let m1 = Arc::new(ScriptedLlm::new(
        "deny-m1",
        vec![
            ScriptedResponse::function_call("transfer", serde_json::json!({"to": "bob"})),
            ScriptedResponse::text("denial-ack"),
        ],
    ));
    let sessions = fx.make_deps().sessions.clone();
    let r1 = build_gov(sessions.clone(), t2, m1 as Arc<dyn Llm>, dtoolset.clone());
    let (ev1, errs1) = collect_runner(
        r1.run_with_config(
            UserId::try_from(u2.to_string().as_str()).unwrap_or_else(|e| panic!("u: {e}")),
            SessionId::try_from(s2.to_string().as_str()).unwrap_or_else(|e| panic!("s: {e}")),
            Content::new("user").with_text("transfer money"),
            Some(approval_rc(stores.approvals.clone())),
        )
        .await
        .unwrap_or_else(|e| panic!("deny run1: {}", e.message)),
    )
    .await;
    assert!(errs1.is_empty(), "deny turn1 errs: {errs1:?}");
    let dfp = ev1
        .iter()
        .find_map(|e| {
            e.actions
                .tool_confirmation
                .as_ref()
                .map(|r| r.fingerprint())
        })
        .unwrap_or_else(|| panic!("deny hold fp missing"));
    assert!(
        control
            .approve(&scope2, &dfp, ToolApproval::deny())
            .await
            .unwrap_or_else(|e| panic!("deny approve: {e}"))
    );

    let m2 = Arc::new(ScriptedLlm::new(
        "deny-m2",
        vec![ScriptedResponse::text("denial-ack")],
    ));
    // resume 需新 script 时重挂 runner（runner1 model 已耗 script，用 m2 建 runner2 同 session_service 共享历史）
    let r2 = build_gov(sessions, t2, m2 as Arc<dyn Llm>, dtoolset);
    let (_, errs2) = collect_runner(
        r2.run_with_config(
            UserId::try_from(u2.to_string().as_str()).unwrap_or_else(|e| panic!("u: {e}")),
            SessionId::try_from(s2.to_string().as_str()).unwrap_or_else(|e| panic!("s: {e}")),
            Content::new("user"),
            Some(approval_rc(stores.approvals.clone())),
        )
        .await
        .unwrap_or_else(|e| panic!("deny run2: {}", e.message)),
    )
    .await;
    assert!(errs2.is_empty(), "deny resume errs: {errs2:?}");
    assert_eq!(deny_calls.load(Ordering::SeqCst), 0, "拒绝决定后工具零执行");
    assert_eq!(decision_rows(&stores, &dfp).await, 0, "deny 决定被单次消费");
    assert!(
        stores
            .approvals
            .pending(&scope2)
            .await
            .unwrap_or_default()
            .is_empty(),
        "deny 后 pending 清空"
    );

    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// M-1：park 前 cancel 落库 → Cancelled 而非 Waiting
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_park_directive_with_prior_cancel_goes_cancelled_not_waiting() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let slice =
        Arc::new(SliceRunStore::new(stores.inner_runs.clone()).with_lease_ttl(cfg.lease_ttl));

    // Case 1：park 前 cancel_requested 已落库 → finish(park 指令) 转 Cancelled。
    let r1 = match slice
        .enqueue(
            NewRun::new(
                &cfg.queue,
                tenant.to_string(),
                owner.to_string(),
                agent::native_kernel::NATIVE_TARGET,
                serde_json::json!({"text":"m1a"}),
            )
            .with_session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("enq1: {e}"))
    {
        Enqueued::Created(r) => r,
        _ => panic!("expected Created"),
    };
    let c1 = slice
        .claim(&cfg.queue, "w1", cfg.lease_ttl)
        .await
        .unwrap_or_else(|e| panic!("claim1: {e}"))
        .unwrap_or_else(|| panic!("c1 none"));
    slice
        .request_cancel(&r1.run_id)
        .await
        .unwrap_or_else(|e| panic!("req cancel: {e}"));
    let finished1 = slice
        .finish(
            &r1.run_id,
            c1.epoch,
            RunOutcome::Completed(park_directive_payload(
                session.to_string(),
                vec!["fp-m1".into()],
            )),
        )
        .await
        .unwrap_or_else(|e| panic!("finish park1: {e}"));
    assert_eq!(
        finished1.state,
        RunState::Cancelled,
        "M-1：pre-park cancel 刷新命中后必须收口 Cancelled"
    );
    assert_eq!(
        slice
            .get(&r1.run_id)
            .await
            .unwrap_or_else(|e| panic!("get1: {e}"))
            .unwrap_or_else(|| panic!("row"))
            .state,
        RunState::Cancelled
    );

    // Case 2：无 cancel → 正常进入 Waiting + AwaitingApproval 且释放租约（供 M-2 on_finish 状态对照）。
    let r2 = match slice
        .enqueue(
            NewRun::new(
                &cfg.queue,
                tenant.to_string(),
                owner.to_string(),
                agent::native_kernel::NATIVE_TARGET,
                serde_json::json!({"text":"m1b"}),
            )
            .with_session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("enq2: {e}"))
    {
        Enqueued::Created(r) => r,
        _ => panic!("expected Created"),
    };
    let c2 = slice
        .claim(&cfg.queue, "w1", cfg.lease_ttl)
        .await
        .unwrap_or_else(|e| panic!("claim2: {e}"))
        .unwrap_or_else(|| panic!("c2 none"));
    let finished2 = slice
        .finish(
            &r2.run_id,
            c2.epoch,
            RunOutcome::Completed(park_directive_payload(
                session.to_string(),
                vec!["fp-m1b".into()],
            )),
        )
        .await
        .unwrap_or_else(|e| panic!("finish park2: {e}"));
    assert_eq!(finished2.state, RunState::Waiting);
    assert!(finished2.lease_owner.is_none());
    assert!(matches!(
        finished2.checkpoint,
        Some(RunCheckpointRef::AwaitingApproval { .. })
    ));
    assert!(
        finished2.not_before.is_none(),
        "无限期等待不被空闲 poll 重领"
    );

    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// M-2：run_timeout 与并发 EXHAUST sweep 幂等
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_run_timeout_produces_failed_row_and_single_error_terminal_frame() {
    #[derive(Debug)]
    struct LongStream;
    #[async_trait::async_trait]
    impl Llm for LongStream {
        fn name(&self) -> &str {
            "long-stream"
        }
        async fn generate_content(
            &self,
            _r: LlmRequest,
            _s: bool,
        ) -> adk_core::Result<LlmResponseStream> {
            Ok(Box::pin(futures::stream::unfold(0u32, |i| async move {
                if i >= 50 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                Some((Ok(partial_text(&format!("c{i}"))), i + 1))
            })))
        }
    }
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(Arc::new(LongStream)));
    let cfg = NativeKernelConfig {
        run_timeout: Duration::from_millis(600),
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let sub = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("to-biz", "timeout test"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(15)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "run_timeout 恰 1 终态帧：{events:?}"
    );
    assert!(
        matches!(events.last(), Some(wire::SseEvent::RunError { .. })),
        "超时兜底发 RunError：{events:?}"
    );
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("row"));
    assert_eq!(rec.state, RunState::Failed);
    assert_eq!(
        rec.attempt, 1,
        "run_timeout Failure::fatal retryable=false 不重跑"
    );
    assert!(
        rec.error.as_deref().unwrap_or("").contains("timed out"),
        "error 含超时说明：{:?}",
        rec.error
    );
    let rows = fx
        .transcript_reader()
        .read(session, 0, 200)
        .await
        .unwrap_or_else(|e| panic!("read: {e}"));
    assert!(
        rows.iter()
            .any(|r| r.kind == transcript::EventKind::RUN_ERROR),
        "transcript 有 RUN_ERROR 行"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_concurrent_exhaust_sweeps_emit_exactly_one_row_and_frame() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores1 = fx.stores().await;
    let stores2 = fx.stores().await;

    // 造真实框架 EXHAUST 行：max_attempts=1，claim 后不 finish 等租约过期，再由他人 claim 触发 EXHAUST。
    let biz_id = "exhaust-biz-1".to_string();
    let created = match stores1
        .inner_runs
        .enqueue(
            NewRun::new(
                &cfg.queue,
                tenant.to_string(),
                owner.to_string(),
                agent::native_kernel::NATIVE_TARGET,
                serde_json::json!({"run_id": biz_id, "text":"ex"}),
            )
            .with_session_id(session.to_string())
            .with_max_attempts(1),
        )
        .await
        .unwrap_or_else(|e| panic!("enq: {e}"))
    {
        Enqueued::Created(r) => r,
        _ => panic!("expected Created"),
    };
    let c1 = stores1
        .inner_runs
        .claim(&cfg.queue, "crash-worker", Duration::from_millis(350))
        .await
        .unwrap_or_else(|e| panic!("claim: {e}"))
        .unwrap_or_else(|| panic!("c1 none"));
    assert_eq!(c1.epoch, 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let none_after_exhaust = stores1
        .inner_runs
        .claim(&cfg.queue, "other-worker", Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("claim2: {e}"));
    assert!(none_after_exhaust.is_none(), "EXHAUST 后无更多候选");
    let dead = stores1
        .inner_runs
        .get(&created.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("row"));
    assert_eq!(dead.state, RunState::Failed);
    assert!(
        dead.error
            .as_deref()
            .unwrap_or("")
            .starts_with(NATIVE_EXHAUST_ERROR_PREFIX),
        "框架 EXHAUST 前缀确认：{:?}",
        dead.error
    );

    // 节点 B 订阅共享 bus（订阅先于 sweep）。
    let bus_b = bus::EventBus::new(Arc::clone(&fx.broker) as Arc<dyn kv_core::PubSub>);
    let mut bus_rx = bus_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    let c_sweep1 = fx.node_control(&cfg, stores1.clone());
    let c_sweep2 = NativeControlPlane::new(
        cfg.clone(),
        fx.make_deps(),
        Arc::new(SliceRunStore::new(stores2.inner_runs.clone())),
        stores2.clone(),
        fx.bus_for_node(),
    );
    let (r1, r2) = tokio::join!(
        c_sweep1.sweep_exhaust_failures(),
        c_sweep2.sweep_exhaust_failures()
    );
    let sum = r1.unwrap_or(0) + r2.unwrap_or(0);
    assert_eq!(sum, 1, "两个 sweep 并发只有一个胜家发射（原子标记互斥）");

    // 再跑两轮并发重扫验证幂等不再发射。
    let (r3, r4) = tokio::join!(
        c_sweep1.sweep_exhaust_failures(),
        c_sweep2.sweep_exhaust_failures()
    );
    assert_eq!(r3.unwrap_or(0) + r4.unwrap_or(0), 0);

    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut frames = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), bus_rx.recv()).await {
        frames.push(ev);
    }
    assert_eq!(frames.len(), 1, "共享 bus 只收到 1 帧终态：{frames:?}");
    assert!(
        matches!(frames[0], wire::SseEvent::RunInterrupted { ref run_id, .. } if run_id == &biz_id)
    );

    let term_rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .filter(
            db_entities::session_events::Column::Kind.eq(transcript::EventKind::RUN_INTERRUPTED),
        )
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("q rows: {e}"));
    let mine = term_rows
        .iter()
        .filter(|r| {
            r.meta
                .as_ref()
                .and_then(|m| m.get("runId"))
                .and_then(|v| v.as_str())
                == Some(biz_id.as_str())
        })
        .count();
    assert_eq!(mine, 1, "transcript 只补 1 条终态行");

    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_queued_run_without_attempt_still_emits_single_terminal_frame() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    // 不启动任何 worker：确保 run 停在 Queued，模拟「enqueue 后立即 cancel」未认领窗。
    let control = fx.node_control(&cfg, fx.stores().await);
    let mut rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("q-cancel", "立刻取消"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let fired = control
        .cancel(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert!(fired);
    let frames = collect_until_terminal(&mut rx, Duration::from_secs(5)).await;
    assert_eq!(
        frames.len(),
        1,
        "Queued 直接取消也必须立刻收到唯一终态帧，不挂流：{frames:?}"
    );
    assert!(matches!(frames[0], wire::SseEvent::RunInterrupted { .. }));
    let rec = control.subscribe_session(session).await.ok();
    drop(rec);
    let row = fx
        .stores()
        .await
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("row"));
    assert_eq!(row.state, RunState::Cancelled);
    assert_eq!(
        row.attempt, 0,
        "未认领行保持 attempt=0 证明确属未启 attempt 的取消"
    );
    let term_rows = fx
        .transcript_reader()
        .read(session, 0, 50)
        .await
        .unwrap_or_else(|e| panic!("read: {e}"));
    let tc = term_rows
        .iter()
        .filter(|r| {
            matches!(
                r.kind,
                transcript::EventKind::RUN_FINISHED
                    | transcript::EventKind::RUN_ERROR
                    | transcript::EventKind::RUN_INTERRUPTED
            )
        })
        .count();
    assert_eq!(tc, 1, "transcript 仅 1 条终态行");
    fx.cleanup().await;
}
