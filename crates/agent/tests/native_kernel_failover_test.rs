//! 原生多节点垂直切片集成测试（第二批：并发互斥/崩溃接管/fencing、非重试错误、prune 隔离、多租户）。
//! 全部离线脚本假模型，零外部 LLM API 额度，零 Redis/Docker/外部服务。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    Content, Llm, LlmRequest, LlmResponseStream, NewRun, OnConflict, Part, RunOutcome, RunState,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::{NativeModelProvider, verify_stale_session_write_rejected};
use futures::StreamExt as _;
use harness::*;
use uuid::Uuid;

#[derive(Debug)]
struct TrackConcurrencyLlm {
    inner: Arc<ScriptedLlm>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Llm for TrackConcurrencyLlm {
    fn name(&self) -> &str {
        self.inner.name()
    }
    async fn generate_content(
        &self,
        req: LlmRequest,
        stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(cur, Ordering::SeqCst);
        match self.inner.generate_content(req, stream).await {
            Ok(mut s) => {
                let active = Arc::clone(&self.active);
                let wrapped = async_stream::stream! {
                    struct DecOnDrop(Arc<AtomicUsize>);
                    impl Drop for DecOnDrop {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _guard = DecOnDrop(active);
                    while let Some(item) = futures::StreamExt::next(&mut s).await {
                        yield item;
                    }
                };
                Ok(Box::pin(wrapped))
            }
            Err(e) => {
                self.active.fetch_sub(1, Ordering::SeqCst);
                Err(e)
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t5a_two_workers_concurrency_key_no_double_execution() {
    let started = Arc::new(AtomicBool::new(false));
    let tool_active = Arc::new(AtomicUsize::new(0));
    let tool_max = Arc::new(AtomicUsize::new(0));
    let toolset = build_registry(vec![Arc::new(SlowEchoTool {
        delay: Duration::from_millis(350),
        started,
        active: tool_active,
        max_active: Arc::clone(&tool_max),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let base_llm = Arc::new(ScriptedLlm::new(
        "t5a",
        vec![
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"r": 1})),
            ScriptedResponse::text("done-1"),
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"r": 2})),
            ScriptedResponse::text("done-2"),
        ],
    ));
    let max_llm = Arc::new(AtomicUsize::new(0));
    let tracked = Arc::new(TrackConcurrencyLlm {
        inner: Arc::clone(&base_llm),
        active: Arc::new(AtomicUsize::new(0)),
        max_active: Arc::clone(&max_llm),
    });
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(tracked as Arc<dyn Llm>));

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models.clone(), true, None);
    let node_b = fx.spawn_node(&cfg, stores_b, models, true, None);

    let control_b = fx.node_control(&cfg, fx.stores().await);
    let sub1 = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("t5-run-1", "first"),
            OnConflict::Enqueue,
        )
        .await
        .unwrap_or_else(|e| panic!("submit1: {e}"));
    wait_until("run1 Running", Duration::from_secs(10), || {
        let c = Arc::clone(&control_b);
        async move {
            c.run_status(tenant, session)
                .await
                .map(|x| x.state == Some(RunState::Running))
                .unwrap_or(false)
        }
    })
    .await;

    let rej = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("t5-run-rej", "reject-me"),
            OnConflict::Reject,
        )
        .await;
    assert!(
        matches!(rej, Err(util::AppError::Conflict(_))),
        "OnConflict::Reject 须拒绝同会话第二 run，实际 {rej:?}"
    );

    let sub2 = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("t5-run-2", "second"),
            OnConflict::Enqueue,
        )
        .await
        .unwrap_or_else(|e| panic!("submit2: {e}"));

    wait_until("两个 run 均 Completed", Duration::from_secs(20), || {
        let runs = stores_a.inner_runs.clone();
        let id1 = sub1.durable_run_id.clone();
        let id2 = sub2.durable_run_id.clone();
        async move {
            matches!(runs.get(&id1).await, Ok(Some(r)) if r.state == RunState::Completed)
                && matches!(runs.get(&id2).await, Ok(Some(r)) if r.state == RunState::Completed)
        }
    })
    .await;
    assert_eq!(
        tool_max.load(Ordering::SeqCst),
        1,
        "同会话双 run 工具执行无重叠"
    );
    assert_eq!(
        max_llm.load(Ordering::SeqCst),
        1,
        "同会话双 run 模型循环无重叠"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    if let Some(w) = node_b.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[derive(Debug)]
struct CrashOnceLlm {
    calls: AtomicUsize,
    second_requests_have_user: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Llm for CrashOnceLlm {
    fn name(&self) -> &str {
        "crash-once"
    }
    async fn generate_content(
        &self,
        req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            let first = partial_text("before-crash-partial");
            Ok(Box::pin(
                futures::stream::once(async move { Ok(first) }).chain(futures::stream::pending()),
            ))
        } else {
            let has_user = req.contents.iter().any(|c| {
                c.role == "user" && c.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("unique-crash-prompt-xyz")))
            });
            self.second_requests_have_user
                .store(has_user, Ordering::SeqCst);
            Ok(Box::pin(async_stream::stream! {
                yield Ok(partial_text("recovering-chunk"));
                tokio::time::sleep(Duration::from_millis(700)).await;
                yield Ok(final_text("recovered-final-answer"));
            }))
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t5b_crash_worker_takeover_single_user_row_old_epoch_fenced_no_orphan_heartbeat() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let recovered_sees_user = Arc::new(AtomicBool::new(false));
    let llm = Arc::new(CrashOnceLlm {
        calls: AtomicUsize::new(0),
        second_requests_have_user: Arc::clone(&recovered_sees_user),
    });
    let llm_calls_for_wait = Arc::clone(&llm);
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = agent::native_kernel::NativeKernelConfig {
        lease_ttl: Duration::from_millis(900),
        poll_interval: Duration::from_millis(30),
        max_attempts: 5,
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models.clone(), true, None);
    let control_b = fx.node_control(&cfg, stores_b.clone());

    let sub = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-t5b", "unique-crash-prompt-xyz"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    let identity =
        agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("identity: {e}"));
    wait_until(
        "attempt1 用户 turn 与 checkpoint 就绪",
        Duration::from_secs(10),
        || {
            let calls_probe = Arc::clone(&llm_calls_for_wait);
            let runs = stores_a.inner_runs.clone();
            let id = sub.durable_run_id.clone();
            let sessions = Arc::clone(&fx.sessions);
            let identity = identity.clone();
            async move {
                // 确保 attempt 1 已真正进入模型调用（消费 CrashOnceLlm 第 0 支挂流脚本）再 abort，
                // 否则 B 接管会消费第 0 支脚本永久挂起（测试同步竞态，非放宽任何断言）。
                if calls_probe.calls.load(Ordering::SeqCst) < 1 {
                    return false;
                }
                let Ok(Some(r)) = runs.get(&id).await else {
                    return false;
                };
                if r.attempt != 1 || r.state != RunState::Running || r.checkpoint.is_none() {
                    return false;
                }
                match adk_session::SessionService::get_for_identity(&*sessions, &identity).await {
                    Ok(s) => s.events().all().iter().any(|ev| {
                        ev.author == "user"
                            && ev
                                .llm_response
                                .content
                                .as_ref()
                                .is_some_and(|c| !c.parts.is_empty())
                    }),
                    Err(_) => false,
                }
            }
        },
    )
    .await;
    let before_crash = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    let old_epoch = before_crash.lease_epoch;
    let hb_at_abort = before_crash.heartbeat_at;

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    tokio::time::sleep(Duration::from_millis(350)).await;
    let after_abort = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        after_abort.heartbeat_at, hb_at_abort,
        "崩溃后旧 worker 不得残留孤儿心跳继续续租"
    );
    assert_eq!(
        after_abort.lease_epoch, old_epoch,
        "崩溃后租约未到期前 epoch 不应变"
    );

    let node_b = fx.spawn_node(&cfg, stores_b.clone(), models, true, None);
    wait_until("B 接管 attempt=2 Running", Duration::from_secs(10), || {
        let runs = stores_b.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.attempt == 2 && r.lease_epoch > old_epoch && r.state == RunState::Running) }
    })
    .await;

    let hb_err = stores_a
        .inner_runs
        .heartbeat(&sub.durable_run_id, old_epoch, cfg.lease_ttl)
        .await;
    assert!(
        matches!(&hb_err, Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE),
        "旧 epoch 心跳必须 stale_epoch：{hb_err:?}"
    );
    let cp_err = stores_a
        .inner_runs
        .set_checkpoint(
            &sub.durable_run_id,
            old_epoch,
            adk_core::RunCheckpointRef::Session {
                session_id: session.to_string(),
                invocation_id: None,
            },
        )
        .await;
    assert!(
        matches!(&cp_err, Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE),
        "旧 epoch checkpoint 必须拒绝：{cp_err:?}"
    );
    let fin_err = stores_a
        .inner_runs
        .finish(
            &sub.durable_run_id,
            old_epoch,
            RunOutcome::Completed(serde_json::json!({"hijack": true})),
        )
        .await;
    assert!(
        matches!(&fin_err, Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE),
        "旧 epoch finish 必须被 fencing 拒绝：{fin_err:?}"
    );

    let zombie_ev = {
        let mut e = adk_core::Event::new("late-zombie-inv");
        e.author = "user".into();
        e.llm_response.content =
            Some(Content::new("user").with_text("late-zombie-message-should-not-appear"));
        e
    };
    let track = node_b
        .executor
        .run_store()
        .detached_track(old_epoch, Duration::from_secs(3600));
    let w_err = verify_stale_session_write_rejected(
        Arc::clone(&fx.sessions) as Arc<dyn adk_session::SessionService>,
        stores_a.inner_runs.clone(),
        track,
        tenant,
        owner,
        session,
        &sub.durable_run_id,
        old_epoch,
        zombie_ev,
    )
    .await;
    assert!(
        matches!(&w_err, Err(e) if e.code == adk_core::run_store::RUN_STALE_EPOCH_CODE),
        "旧主迟醒写会话必须被 fencing 挡住：{w_err:?}"
    );

    wait_until("B 完成 run", Duration::from_secs(15), || {
        let runs = stores_b.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;
    let sess = adk_session::SessionService::get_for_identity(&*fx.sessions, &identity)
        .await
        .unwrap_or_else(|e| panic!("get sess: {e}"));
    let all_events = sess.events().all();
    let user_evs: Vec<_> = all_events.iter().filter(|e| e.author == "user").collect();
    assert_eq!(
        user_evs.len(),
        1,
        "接管恢复后会话 user 事件必须恰 1 条（空 resume turn 已抑制）：{user_evs:?}"
    );
    assert!(
        recovered_sees_user.load(Ordering::SeqCst),
        "恢复模型请求中仍能看到完整用户上下文"
    );
    assert!(
        all_events.iter().all(|e| {
            !e.llm_response
                .content
                .as_ref()
                .map(|c| {
                    c.parts
                        .iter()
                        .any(|p| matches!(p, Part::Text { text } if text.contains("late-zombie")))
                })
                .unwrap_or(false)
        }),
        "会话不得含迟醒旧主写入的 zombie 事件"
    );

    // transcript 业务回放面（刷新看到的用户消息行）也恰 1 行。
    let rows = fx
        .transcript_reader()
        .read(session, 0, 200)
        .await
        .unwrap_or_else(|e| panic!("transcript read: {e}"));
    let user_rows = rows
        .iter()
        .filter(|r| {
            r.kind == transcript::EventKind::MESSAGE && r.role == Some(transcript::EventRole::USER)
        })
        .count();
    assert_eq!(
        user_rows,
        1,
        "transcript 用户消息行恰 1 条，实际 {user_rows}：rows={}",
        rows.len()
    );

    let final_rec = stores_b
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(final_rec.state, RunState::Completed);
    assert!(
        final_rec.lease_owner.is_none() && final_rec.lease_expires_at.is_none(),
        "终态无残留租约"
    );

    if let Some(w) = node_b.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t6_non_retryable_llm_400_single_attempt_failed_terminal_not_overwritten() {
    let mock = Arc::new(
        llm::test_support::MockLlm::new(
            "t6-400",
            vec![vec![final_text("should-not-succeed-after-400")]],
        )
        .with_error_at_turn(
            0,
            adk_core::AdkError::new(
                adk_core::ErrorComponent::Model,
                adk_core::ErrorCategory::InvalidInput,
                "llm.http_400",
                "bad request: schema rejected (400)",
            ),
        ),
    );
    assert!(
        !adk_core::AdkError::new(
            adk_core::ErrorComponent::Model,
            adk_core::ErrorCategory::InvalidInput,
            "llm.http_400",
            "x"
        )
        .is_retryable()
    );
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(mock.clone() as Arc<dyn Llm>));
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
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
            &run_input("biz-t6", "触发400"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(15)).await;
    assert_eq!(
        events.iter().filter(|e| is_terminal_ev(e)).count(),
        1,
        "SSE 终态唯一：{events:?}"
    );
    assert!(
        matches!(events.last(), Some(wire::SseEvent::RunError { .. })),
        "终态帧应为 RunError 而非 RunFinished：{events:?}"
    );

    tokio::time::sleep(Duration::from_millis(600)).await;
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        rec.state,
        RunState::Failed,
        "非重试 400 必须 Failed 终态（不被二次 finish 覆盖成 Completed）"
    );
    assert_eq!(
        rec.attempt, 1,
        "非重试错误 attempt 恒 1，实际 {}",
        rec.attempt
    );
    assert!(
        rec.error.as_deref().unwrap_or("").contains("llm.http_400"),
        "error 记录真实 400：{:?}",
        rec.error
    );
    assert_eq!(mock.recorded().len(), 1, "模型只被调用一次，没有重跑");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t6b_retryable_429_requeues_and_recovers_on_second_attempt() {
    let mut err = adk_core::AdkError::new(
        adk_core::ErrorComponent::Model,
        adk_core::ErrorCategory::RateLimited,
        "llm.http_429",
        "rate limited",
    );
    err.retry.retry_after_ms = Some(50);
    assert!(err.is_retryable());
    let mock = Arc::new(
        llm::test_support::MockLlm::new("t6b-429", vec![vec![final_text("ok-after-retry")]])
            .with_error_at_turn(0, err),
    );
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(mock.clone() as Arc<dyn Llm>));
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control = fx.node_control(&cfg, stores_a.clone());
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-t6b", "触发429"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("429 重试后 Completed", Duration::from_secs(15), || {
        let runs = stores_a.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(rec.attempt, 2, "可重试 429 应在 attempt=2 成功");
    assert_eq!(mock.recorded().len(), 2);
    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t7_retain_finished_none_preserves_other_queue_and_old_finished_rows() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let raw = &stores.inner_runs;

    let adj_queue = format!("adjacent-{}", Uuid::now_v7().simple());
    let adj = match raw
        .enqueue(
            NewRun::new(
                &adj_queue,
                tenant.to_string(),
                owner.to_string(),
                "other-target",
                serde_json::json!({"text":"adj"}),
            )
            .with_max_attempts(1),
        )
        .await
        .unwrap_or_else(|e| panic!("adj enq: {e}"))
    {
        adk_core::Enqueued::Created(r) => r,
        other => panic!("adj enq expected Created: {other:?}"),
    };
    let claimed_adj = raw
        .claim(&adj_queue, "adj-worker", Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| panic!("adj claim: {e}"))
        .unwrap_or_else(|| panic!("adj claim none"));
    raw.finish(
        &adj.run_id,
        claimed_adj.epoch,
        RunOutcome::Completed(serde_json::json!({"ok": true})),
    )
    .await
    .unwrap_or_else(|e| panic!("adj finish: {e}"));

    let old_native = match raw
        .enqueue(
            NewRun::new(
                &cfg.queue,
                tenant.to_string(),
                owner.to_string(),
                agent::native_kernel::NATIVE_TARGET,
                serde_json::json!({"text":"old"}),
            )
            .with_max_attempts(1),
        )
        .await
        .unwrap_or_else(|e| panic!("old enq: {e}"))
    {
        adk_core::Enqueued::Created(r) => r,
        other => panic!("old enq expected Created: {other:?}"),
    };
    let c_old = raw
        .claim(&cfg.queue, "old-w", Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| panic!("old claim: {e}"))
        .unwrap_or_else(|| panic!("old claim none"));
    raw.finish(
        &old_native.run_id,
        c_old.epoch,
        RunOutcome::Completed(serde_json::json!({"ok":"old"})),
    )
    .await
    .unwrap_or_else(|e| panic!("old finish: {e}"));

    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("本测试只用 SQLite"));
    let two_days_ago_us = chrono::Utc::now().timestamp_micros() - 2 * 24 * 3600 * 1_000_000i64;
    sqlx::query("UPDATE adk_runs SET updated_at_us = $1 WHERE run_id IN ($2, $3)")
        .bind(two_days_ago_us)
        .bind(&adj.run_id)
        .bind(&old_native.run_id)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("backdate updated_at_us: {e}"));

    let llm = Arc::new(ScriptedLlm::new(
        "t7",
        vec![ScriptedResponse::text("t7-fresh-done")],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let deps = fx.make_deps();
    let slice = Arc::new(agent::native_kernel::SliceRunStore::new(
        stores.inner_runs.clone(),
    ));
    let executor = Arc::new(agent::native_kernel::NativeExecutor::new(
        cfg.clone(),
        deps,
        models,
        stores.clone(),
        slice,
        fx.bus_for_node(),
    ));
    let worker_cfg = cfg.worker_config("t7-worker");
    assert!(worker_cfg.retain_finished.is_none());
    let worker = agent::native_kernel::NativeWorker::spawn_with_config(&executor, worker_cfg);
    let control = fx.node_control(&cfg, stores.clone());
    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("t7-fresh", "hi"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("原生新 run 完成", Duration::from_secs(10), || {
        let runs = stores.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(
        raw.get(&adj.run_id)
            .await
            .unwrap_or_else(|e| panic!("get adj: {e}"))
            .is_some(),
        "邻队列完成行绝不被 prune（R-2）"
    );
    assert!(
        raw.get(&old_native.run_id)
            .await
            .unwrap_or_else(|e| panic!("get old: {e}"))
            .is_some(),
        "超 24h 的旧完成行在 retain_finished=None 下保留"
    );
    worker.abort();
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t8_multi_tenant_app_name_same_queue_no_miss_no_cross_tenant_leak() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (t1, team1, u1) = fx.add_tenant().await;
    let (t2, team2, u2) = fx.add_tenant().await;
    let s1 = fx.session(t1, u1).await;
    let s2 = fx.session(t2, u2).await;

    let secret1 = "TENANT1-SECRET-PROMPT-AAA";
    let secret2 = "TENANT2-SECRET-PROMPT-BBB";
    let llm1 = Arc::new(ScriptedLlm::new(
        "tenant-1-model",
        vec![ScriptedResponse::text("t1-reply")],
    ));
    let llm2 = Arc::new(ScriptedLlm::new(
        "tenant-2-model",
        vec![ScriptedResponse::text("t2-reply")],
    ));
    let map = MapModelProvider::with_default(Arc::new(ScriptedLlm::new(
        "unused-default",
        vec![ScriptedResponse::text("wrong-default")],
    )));
    map.by_session.insert(s1, llm1.clone() as Arc<dyn Llm>);
    map.by_session.insert(s2, llm2.clone() as Arc<dyn Llm>);
    let models: Arc<dyn NativeModelProvider> = Arc::new(map);

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let stores_b = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models.clone(), true, None);
    let node_b = fx.spawn_node(&cfg, stores_b.clone(), models, true, None);
    let control_a = fx.node_control(&cfg, stores_a.clone());
    let control_b = fx.node_control(&cfg, stores_b);

    let sub1 = control_a
        .submit(
            t1,
            team1,
            u1,
            s1,
            &run_input("t8-biz-1", secret1),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("sub1: {e}"));
    let sub2 = control_b
        .submit(
            t2,
            team2,
            u2,
            s2,
            &run_input("t8-biz-2", secret2),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("sub2: {e}"));

    wait_until(
        "两个租户 run 都 Completed",
        Duration::from_secs(15),
        || {
            let runs = stores_a.inner_runs.clone();
            let id1 = sub1.durable_run_id.clone();
            let id2 = sub2.durable_run_id.clone();
            async move {
                matches!(runs.get(&id1).await, Ok(Some(r)) if r.state == RunState::Completed)
                    && matches!(runs.get(&id2).await, Ok(Some(r)) if r.state == RunState::Completed)
            }
        },
    )
    .await;

    let r1 = stores_a
        .inner_runs
        .get(&sub1.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    let r2 = stores_a
        .inner_runs
        .get(&sub2.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        r1.app_name,
        t1.to_string(),
        "run1 app_name 保持 tenant1 UUID（零迁移）"
    );
    assert_eq!(
        r2.app_name,
        t2.to_string(),
        "run2 app_name 保持 tenant2 UUID（零迁移）"
    );

    let text_of_req = |m: &Arc<ScriptedLlm>| -> String {
        m.requests()
            .iter()
            .flat_map(|req| req.contents.iter().flat_map(|c| c.parts.iter()))
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let tx1 = text_of_req(&llm1);
    let tx2 = text_of_req(&llm2);
    assert!(
        tx1.contains(secret1) && !tx1.contains(secret2),
        "模型1只见租户1输入：{tx1}"
    );
    assert!(
        tx2.contains(secret2) && !tx2.contains(secret1),
        "模型2只见租户2输入：{tx2}"
    );

    let id1 = agent::identity_of(t1, u1, s1).unwrap_or_else(|e| panic!("id: {e}"));
    let id2 = agent::identity_of(t2, u2, s2).unwrap_or_else(|e| panic!("id: {e}"));
    let sess1 = adk_session::SessionService::get_for_identity(&*fx.sessions, &id1)
        .await
        .unwrap_or_else(|e| panic!("sess1: {e}"));
    let sess2 = adk_session::SessionService::get_for_identity(&*fx.sessions, &id2)
        .await
        .unwrap_or_else(|e| panic!("sess2: {e}"));
    assert_eq!(sess1.app_name(), t1.to_string());
    assert_eq!(sess2.app_name(), t2.to_string());
    let model_text1: String = sess1
        .events()
        .all()
        .iter()
        .filter(|e| e.author != "user")
        .flat_map(|e| e.llm_response.content.iter().flat_map(|c| c.parts.iter()))
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let model_text2: String = sess2
        .events()
        .all()
        .iter()
        .filter(|e| e.author != "user")
        .flat_map(|e| e.llm_response.content.iter().flat_map(|c| c.parts.iter()))
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(model_text1, "t1-reply");
    assert_eq!(model_text2, "t2-reply");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    if let Some(w) = node_b.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
