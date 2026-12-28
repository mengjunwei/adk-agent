//! High-1 会话硬删回归测试（全部离线假模型 + 真实 SQLite 连接池 + 真实 `session::SessionService::purge`）：
//! 覆盖 Queued 删除不复活/派生表零残留、Running 流式中途删除 attempt 短窗口停止且不写新会话事件/终态帧、
//! 已删会话 EXHAUST sweep 第二轮起零 DB 写事务（无 INSERT/DELETE 标记死循环），以及绕过 `purge` 的
//! 租户级 raw SQL 级联删除（`delete_tenant`/`delete_account` 同款 SQL 形态）下 fence 兜底不复活。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{Llm, LlmRequest, LlmResponseStream, NewRun, OnConflict, RunFilter, RunState};
use agent::native_kernel::{NATIVE_TARGET, NativeControlPlane, NativeModelProvider, NativeWorker};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use sqlx::Row as _;

use harness::*;

struct TestPurgeListener(Arc<NativeControlPlane>);

impl session::SessionPurgeListener for TestPurgeListener {
    fn before_session_purge<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }

    fn after_session_purge<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> session::PurgeFuture<'a> {
        Box::pin(async move {
            self.0
                .post_hard_delete_session_cleanup(tenant_id, session_id)
                .await
        })
    }
}

fn biz_purge_service(
    fx: &ClusterFixture,
    control: &Arc<NativeControlPlane>,
) -> Arc<session::SessionService> {
    let svc = session::SessionService::new(fx.db.clone(), fx.transcript_reader());
    svc.set_purge_listener(Some(Arc::new(TestPurgeListener(Arc::clone(control)))));
    Arc::new(svc)
}

async fn session_row_present(fx: &ClusterFixture, session: uuid::Uuid) -> bool {
    db_entities::sessions::Entity::find_by_id(session)
        .one(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询 sessions 失败：{e}"))
        .is_some()
}

async fn session_event_count(fx: &ClusterFixture, session: uuid::Uuid) -> usize {
    db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .all(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查询 session_events 失败：{e}"))
        .len()
}

async fn native_table_count_for_session(
    stores: &agent::native_kernel::NativeStores,
    count_sql: &'static str,
    session: uuid::Uuid,
) -> i64 {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("测试仅跑 SQLite 池"));
    let row = sqlx::query(count_sql)
        .bind(session.to_string())
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("查询派生表计数失败：{e}"));
    row.get::<i64, _>(0)
}

#[derive(Debug)]
struct InfinitePartialLlm {
    calls: AtomicUsize,
    chunks: Arc<AtomicUsize>,
    /// `true` = 只有**第 1 次**调用无限流，后续调用立即给终答。
    ///
    /// 给 `purge_business_rollback_...` 用：该用例在无限流进行中发了一条 steer，
    /// 若 SteerBridge 的 40ms tick 在 `before` 取消前抢到它，P1 既有的
    /// `SteerOutcome::Returned` 路径会在取消**之后**以幂等键 `steer-returned:<id>`
    /// 追加一条 follow-up run（产品语义，正确且保留）。无限流 mock 下这条 follow-up
    /// 会永久运行 → `run_status.unfinished` 合法地恒真 → 用例 9% 假红。
    /// 置 `true` 让 follow-up 正常收尾（真实 LLM 下它本来也会结束），用例观测口径
    /// 回到「原 run 的终态行/帧 + 会话最终回到非 unfinished」。
    /// 其余用例不置位（行为与改动前逐字节一致）。
    followup_terminates: bool,
}

#[async_trait::async_trait]
impl Llm for InfinitePartialLlm {
    fn name(&self) -> &str {
        "infinite-partial-offline"
    }

    async fn generate_content(
        &self,
        _req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call > 0 && self.followup_terminates {
            // 后续调用（steer-returned follow-up run）立即收尾：不制造永久悬挂。
            return Ok(Box::pin(async_stream::stream! {
                yield Ok(final_text("followup-done"));
            }));
        }
        let chunks = Arc::clone(&self.chunks);
        Ok(Box::pin(async_stream::stream! {
            loop {
                chunks.fetch_add(1, Ordering::SeqCst);
                yield Ok(partial_text("stream-chunk"));
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }))
    }
}

fn is_terminal_sse(ev: &wire::SseEvent) -> bool {
    matches!(
        ev,
        wire::SseEvent::RunFinished { .. }
            | wire::SseEvent::RunError { .. }
            | wire::SseEvent::RunInterrupted { .. }
    )
}

// ① Queued 状态删会话：purge 同步取消 native 行 + 清派生行；随后即使迟到 worker 启动、
// 甚至绕过 submit 直接 enqueue 一条同已删会话的 Queued 行（提交/删除竞态窗口漏网），
// worker 认领后 `ensure_session` 只查不建 → 立即 Cancelled，绝不复活 sessions、绝不调模型。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_hard_delete_queued_session_never_resurrected_and_cleans_derived_rows() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let llm = Arc::new(InfinitePartialLlm {
        calls: AtomicUsize::new(0),
        chunks: Arc::new(AtomicUsize::new(0)),
        followup_terminates: false,
    });
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    // 先不启动 worker，确保 run1 以 Queued 落库。
    let node = fx.spawn_node(&cfg, stores.clone(), models, false, None);
    let control = node.control.clone();

    let sub1 = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-hd-q1", "排队后删除不可复活"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let run1 = stores
        .inner_runs
        .get(&sub1.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get run1: {e}"))
        .unwrap_or_else(|| panic!("run1 missing"));

    // 预置 native 派生行残留（steer 收件箱 + 框架 approval pending + decisions）。
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite pool"));
    sqlx::query(
        "INSERT INTO adk_native_steer_inbox \
         (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
         VALUES ($1, $2, $3, $4, 'leftover steer', 'pending', 1)",
    )
    .bind("steer-hd-leftover")
    .bind(tenant.to_string())
    .bind(owner.to_string())
    .bind(session.to_string())
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert steer residual: {e}"));
    sqlx::query(
        "INSERT INTO adk_approval_pending \
         (app_name, user_id, session_id, fingerprint, request, requested_at_us) \
         VALUES ($1, $2, $3, 'fp-hd-leftover', '{}', 1)",
    )
    .bind(tenant.to_string())
    .bind(owner.to_string())
    .bind(session.to_string())
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert approval pending residual: {e}"));

    let purge_svc = biz_purge_service(&fx, &control);
    purge_svc
        .purge(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("purge: {e}"));

    assert!(
        !session_row_present(&fx, session).await,
        "purge 后 sessions 行不存在"
    );
    assert_eq!(session_event_count(&fx, session).await, 0);
    assert_eq!(
        native_table_count_for_session(
            &stores,
            "SELECT COUNT(*) FROM adk_native_steer_inbox WHERE session_id = $1",
            session
        )
        .await,
        0,
        "steer 派生行零残留"
    );
    assert_eq!(
        native_table_count_for_session(
            &stores,
            "SELECT COUNT(*) FROM adk_approval_pending WHERE session_id = $1",
            session
        )
        .await,
        0,
        "框架 approval pending 零残留"
    );
    assert_eq!(
        native_table_count_for_session(
            &stores,
            "SELECT COUNT(*) FROM adk_approval_decisions WHERE session_id = $1",
            session
        )
        .await,
        0
    );
    let runs_after_purge = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list runs: {e}"));
    assert!(
        runs_after_purge
            .iter()
            .all(|r| r.state == RunState::Cancelled),
        "purge 后 Queued native 行同步转 Cancelled：{runs_after_purge:?}"
    );

    // 模拟绕过 submit 会话存在校验的极端并发漏网 Queued 行（input 复用合法序列化结构）。
    let mut raced_input = run1.input.clone();
    raced_input["run_id"] = serde_json::json!("biz-hd-raced-queued");
    stores
        .inner_runs
        .enqueue(
            NewRun::new(
                cfg.queue.clone(),
                tenant.to_string(),
                owner.to_string(),
                NATIVE_TARGET,
                raced_input,
            )
            .with_session_id(session.to_string())
            .with_max_attempts(3),
        )
        .await
        .unwrap_or_else(|e| panic!("enqueue raced run: {e}"));

    // 现在启动 worker，跑过远多于 poll 周期的时长（40ms poll，等 1.5s ≈ 37 个 poll 周期）。
    let worker = NativeWorker::spawn(&node.executor);
    tokio::time::sleep(Duration::from_millis(1500)).await;

    assert!(
        !session_row_present(&fx, session).await,
        "硬删后 worker 认领漏网 Queued 行绝不重建/复活 sessions 行"
    );
    assert_eq!(llm.calls.load(Ordering::SeqCst), 0, "已删会话零模型调用");
    assert_eq!(session_event_count(&fx, session).await, 0, "零新会话事件");
    let runs_final = stores
        .inner_runs
        .list(
            RunFilter::default()
                .queue(&cfg.queue)
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list runs final: {e}"));
    assert!(
        !runs_final.is_empty() && runs_final.iter().all(|r| r.state == RunState::Cancelled),
        "全部 native run 行均为 Cancelled 终态：{runs_final:?}"
    );

    worker.shutdown(Duration::from_secs(5)).await;
    drop(purge_svc);
    drop(node);
    fx.cleanup().await;
}

// ② Running 流式中途删会话：purge 先置 cancel_requested/跳过终态标记再删业务行；在途 attempt
// 在 ~150ms 泵流栅栏核对内停止并 Cancelled 收口；之后会话行不复活、零新会话事件、零终态 bus 帧。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_hard_delete_running_session_stops_attempt_no_new_events() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let chunks = Arc::new(AtomicUsize::new(0));
    let llm = Arc::new(InfinitePartialLlm {
        calls: AtomicUsize::new(0),
        chunks: Arc::clone(&chunks),
        followup_terminates: false,
    });
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let control = node.control.clone();
    let mut bus_rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("subscribe: {e}"));

    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-hd-run", "流式中途删除我"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until(
        "run Running 且流式 chunk 持续产出",
        Duration::from_secs(8),
        || {
            let control = control.clone();
            let chunks = Arc::clone(&chunks);
            async move {
                chunks.load(Ordering::SeqCst) > 5
                    && matches!(
                        control.run_status(tenant, session).await,
                        Ok(st) if st.state == Some(RunState::Running)
                    )
            }
        },
    )
    .await;

    let purge_svc = biz_purge_service(&fx, &control);
    purge_svc
        .purge(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("purge: {e}"));
    while bus_rx.try_recv().is_ok() {}

    // 短窗口内（3s 上限，实测通常 <0.3s）attempt 行转为 Cancelled。
    wait_until("Running 删除后 attempt 短窗口转 Cancelled", Duration::from_secs(3), || {
        let runs = stores.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move {
            matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Cancelled)
        }
    })
    .await;

    let chunks_stopped_at = chunks.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let later_chunks = chunks.load(Ordering::SeqCst);
    assert!(
        later_chunks <= chunks_stopped_at + 1,
        "删除后模型流立即停止产出（{chunks_stopped_at} -> {later_chunks}）"
    );
    assert_eq!(
        llm.calls.load(Ordering::SeqCst),
        1,
        "模型调用总次数不再增长（不重试/不发起新一轮）"
    );
    assert!(
        !session_row_present(&fx, session).await,
        "sessions 行保持不存在"
    );
    assert_eq!(
        session_event_count(&fx, session).await,
        0,
        "删除后不再写入任何新 session_events"
    );
    // 复审 1c：测试目标应为「SSE 端最终 EOF 且会话无脏行」，而非压制一切终态帧——commit 前被取消的 run
    // 若赶在删行前走完 on_finish 正常发 RunInterrupted 是允许的（随后 session_events 已随 purge 清空；
    // 已连 HTTP SSE 的 EOF 由 `native_async_stream_sse` 会话存活探测兜底，HTTP 级测试在
    // `native_hard_delete_closes_open_http_sse_streams` 专门验证）。此处再观察 300ms 确认零新事件。
    while bus_rx.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        session_event_count(&fx, session).await,
        0,
        "停止后持续观察 300ms 仍零新 session_events"
    );

    if let Some(w) = &node.worker {
        w.shutdown(Duration::from_secs(5)).await;
    }
    drop(purge_svc);
    drop(node);
    fx.cleanup().await;
}

// ③ 已删会话的 Failed/EXHAUST 行：连续多轮 sweep 绝不反复写删标记循环（用独立单连接观察
// SQLite `PRAGMA data_version` 证明第 1 轮起即零写事务提交），且对「未走 purge 钩子、直接 raw SQL
// 删 sessions 行」的 EXHAUST 行，第一轮也只补 1 次跳过标记、第 2 轮起零写事务。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_hard_delete_exhaust_failed_sweep_zero_repeated_db_writes() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let s_a = fx.session(tenant, owner).await;
    let s_b = fx.session(tenant, owner).await;

    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let control = fx.node_control(&cfg, stores.clone());
    let purge_svc = biz_purge_service(&fx, &control);

    let sub_a = control
        .submit(
            tenant,
            team,
            owner,
            s_a,
            &run_input("biz-ex-a", "a"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit a: {e}"));
    let sub_b = control
        .submit(
            tenant,
            team,
            owner,
            s_b,
            &run_input("biz-ex-b", "b"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit b: {e}"));

    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite pool"));
    for id in [&sub_a.durable_run_id, &sub_b.durable_run_id] {
        sqlx::query(
            "UPDATE adk_runs SET state = 'failed', error = $2, lease_owner = NULL, \
             lease_expires_at_us = NULL, updated_at_us = $3 WHERE run_id = $1",
        )
        .bind(id)
        .bind("attempts exhausted: simulated lease crash")
        .bind(chrono::Utc::now().timestamp_micros())
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("force exhaust failed: {e}"));
    }

    // A 走完整 purge（前置钩子写跳过标记）；B 绕过钩子 raw SQL 删 sessions 行（模拟外部/历史路径）。
    purge_svc
        .purge(tenant, s_a)
        .await
        .unwrap_or_else(|e| panic!("purge a: {e}"));
    db_entities::sessions::Entity::delete_by_id(s_b)
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("raw delete session b: {e}"));
    assert!(!session_row_present(&fx, s_b).await);

    // 独立单连接池（同一磁盘库文件、不同连接）用 `PRAGMA data_version` 探测来自其他连接的提交写。
    let meas_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&fx.run_url)
        .await
        .unwrap_or_else(|e| panic!("meas pool: {e}"));
    let mut mc = meas_pool
        .acquire()
        .await
        .unwrap_or_else(|e| panic!("meas conn: {e}"));

    let sweep1 = control.sweep_exhaust_failures().await;
    assert_eq!(
        sweep1.unwrap_or_else(|e| panic!("sweep1: {e}")),
        0,
        "已删会话 sweep 不发射任何终态"
    );
    // B 行第一轮可能补写 1 次 skipped 标记，之后再读基准 data_version。
    let dv_after_first = sqlx::query_scalar::<_, i64>("PRAGMA data_version")
        .fetch_one(&mut *mc)
        .await
        .unwrap_or_else(|e| panic!("data_version 1: {e}"));

    for round in 2..=5 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let emitted = control
            .sweep_exhaust_failures()
            .await
            .unwrap_or_else(|e| panic!("sweep round {round}: {e}"));
        assert_eq!(emitted, 0, "第 {round} 轮发射数必须为 0");
    }
    let dv_after_more = sqlx::query_scalar::<_, i64>("PRAGMA data_version")
        .fetch_one(&mut *mc)
        .await
        .unwrap_or_else(|e| panic!("data_version 2: {e}"));
    assert_eq!(
        dv_after_more, dv_after_first,
        "第 2~5 轮 sweep 提交的数据库写事务数必须为 0（无 INSERT/DELETE 标记循环）"
    );
    assert_eq!(session_event_count(&fx, s_a).await, 0);
    assert_eq!(session_event_count(&fx, s_b).await, 0);
    assert!(!session_row_present(&fx, s_a).await);
    assert!(!session_row_present(&fx, s_b).await);

    drop(mc);
    meas_pool.close().await;
    drop(purge_svc);
    drop(control);
    fx.cleanup().await;
}

// ④ 级联/批量 raw SQL 删除路径（`TenantTeamService::delete_tenant` 与 `auth::authn::delete_account`
// 直接 `DELETE FROM sessions WHERE tenant_id/owner_user_id=...` 不经 `purge`）：验证 defense-in-depth
// 下在途 Running attempt 仍被 fence 拦停、绝不复活会话、终态 sweep 不写已删会话。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_tenant_cascade_bypass_delete_sessions_fence_stops_and_never_resurrects() {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let chunks = Arc::new(AtomicUsize::new(0));
    let llm = Arc::new(InfinitePartialLlm {
        calls: AtomicUsize::new(0),
        chunks: Arc::clone(&chunks),
        followup_terminates: false,
    });
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let control = node.control.clone();

    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-cascade", "级联 raw delete 测试"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until(
        "run Running 且模型流已产出",
        Duration::from_secs(8),
        || {
            let control = control.clone();
            let chunks = Arc::clone(&chunks);
            async move {
                chunks.load(Ordering::SeqCst) > 3
                    && matches!(
                        control.run_status(tenant, session).await,
                        Ok(st) if st.state == Some(RunState::Running)
                    )
            }
        },
    )
    .await;

    // 与 `authz/src/tenant_team.rs:307` / `authn` 账号硬删同形态的直删 sessions 表（不经 purge 钩子）。
    db_entities::sessions::Entity::delete_many()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("raw cascade delete sessions: {e}"));

    let events_at_bypass_delete = session_event_count(&fx, session).await;
    wait_until(
        "bypass 删除后 fence 在短窗口内停 attempt",
        Duration::from_secs(3),
        || {
            let runs = stores.inner_runs.clone();
            let id = sub.durable_run_id.clone();
            async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state.is_terminal()) }
        },
    )
    .await;
    let rec = stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run missing"));
    assert_eq!(
        rec.state,
        RunState::Cancelled,
        "会话已删 attempt 按 Cancelled 收口而非 Failed/重试"
    );

    let sweep_n = control
        .sweep_exhaust_failures()
        .await
        .unwrap_or_else(|e| panic!("sweep: {e}"));
    assert_eq!(sweep_n, 0);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !session_row_present(&fx, session).await,
        "级联删除会话绝不复活"
    );
    assert_eq!(
        session_event_count(&fx, session).await,
        events_at_bypass_delete,
        "bypass 删除后 fence 拦截任何新 session_events 写入（行数零增长）"
    );
    assert_eq!(llm.calls.load(Ordering::SeqCst), 1, "无新模型调用");

    if let Some(w) = &node.worker {
        w.shutdown(Duration::from_secs(5)).await;
    }
    drop(node);
    fx.cleanup().await;
}

// 复审 1c 必补测试②：purge 业务事务注入失败回滚（真实 SQLite RAISE(ABORT) trigger 使 DELETE sessions
// 失败回滚整个事务）——`before` 只做了取消，绝不能预写跳过标记或预删派生 steer；断言存活会话的
// 被取消 run 的 `RUN_INTERRUPTED` 终态行正常落 transcript、终态帧正常发 bus、pending steer 未丢、
// run_status 不永久卡 unfinished，且移除 trigger 后重试 purge 可正常删除。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn purge_business_rollback_preserves_terminal_state_for_surviving_session() {
    use sea_orm::ConnectionTrait as _;

    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let chunks = Arc::new(AtomicUsize::new(0));
    let llm = Arc::new(InfinitePartialLlm {
        calls: AtomicUsize::new(0),
        chunks: Arc::clone(&chunks),
        followup_terminates: true,
    });
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let control = node.control.clone();
    let mut bus_rx = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("subscribe: {e}"));

    let sub = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-purge-rb", "purge 回滚下不能吞我的终态"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("run Running 且流式输出中", Duration::from_secs(8), || {
        let c = control.clone();
        let chunks = Arc::clone(&chunks);
        async move {
            chunks.load(Ordering::SeqCst) > 3
                && matches!(c.run_status(tenant, session).await, Ok(st) if st.state == Some(RunState::Running))
        }
    })
    .await;
    // 观测口径说明（P2 评审 §四取证）：这里发 steer 是为了断言回滚后 steer 行不被
    // `before` 提前物理删。SteerBridge 的 40ms tick 若在下面 `before` 取消**之前**抢到
    // 这条 steer，取消会让 `SteeringInbox::close()` 发出 `SteerOutcome::Returned`，
    // 由 P1 既有路径以幂等键 `steer-returned:<steer_id>` 追加一条 follow-up run（合法
    // 产品语义，保留）。本用例的 mock LLM 对 follow-up 调用立即给终答
    // （`followup_terminates: true`），故 follow-up 正常收尾、不制造永久悬挂——
    // 观测目标始终是「原 run（biz-purge-rb）的终态行/帧 + 会话最终回到非 unfinished」。
    let steer_id = control
        .steer(
            tenant,
            owner,
            session,
            "rollback-must-keep-this-steer".into(),
            Vec::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("enqueue steer: {e}"));
    assert!(!steer_id.is_empty());
    while bus_rx.try_recv().is_ok() {}

    // 注入触发器：业务 purge 事务最后 DELETE FROM sessions 时必抛错回滚（会话行不删）。
    fx.db
        .conn()
        .execute_unprepared(
            "CREATE TRIGGER fail_purge_rollback_test BEFORE DELETE ON sessions \
             BEGIN SELECT RAISE(ABORT, 'injected purge business failure'); END",
        )
        .await
        .unwrap_or_else(|e| panic!("create abort trigger: {e}"));

    let purge_svc = biz_purge_service(&fx, &control);
    let err = purge_svc.purge(tenant, session).await;
    assert!(
        err.is_err(),
        "注入业务失败时 purge 必须返回 Err 并回滚：{err:?}"
    );

    fx.db
        .conn()
        .execute_unprepared("DROP TRIGGER IF EXISTS fail_purge_rollback_test")
        .await
        .unwrap_or_else(|e| panic!("drop trigger: {e}"));

    // 1) 会话行仍在（未复活/未误删）。
    assert!(
        session_row_present(&fx, session).await,
        "purge 回滚后 sessions 行必须仍存在"
    );
    // 2) 原有 steer 收件箱行未被 `before` 提前物理删（未被吞）。
    assert_eq!(
        native_table_count_for_session(
            &stores,
            "SELECT COUNT(*) FROM adk_native_steer_inbox WHERE session_id = $1",
            session
        )
        .await,
        1,
        "回滚后 adk_native_steer_inbox 原有 steer 行数保持 1 不被提前删除"
    );
    // 3) 被取消的 native run 行转 Cancelled，且 RunInterrupted 终态行写入 transcript（未被跳过标记吞）。
    wait_until("回滚后被取消 run 落 Cancelled", Duration::from_secs(3), || {
        let runs = stores.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Cancelled) }
    })
    .await;
    wait_until(
        "存活会话 transcript 有 RUN_INTERRUPTED 终态行",
        Duration::from_secs(3),
        || {
            let fx_db = fx.db.clone();
            async move {
                let rows = db_entities::session_events::Entity::find()
                    .filter(db_entities::session_events::Column::SessionId.eq(session))
                    .filter(
                        db_entities::session_events::Column::Kind
                            .eq(transcript::EventKind::RUN_INTERRUPTED),
                    )
                    .all(fx_db.conn())
                    .await
                    .unwrap_or_default();
                rows.iter().any(|m| {
                    m.meta
                        .as_ref()
                        .and_then(|v| v.get("runId").and_then(|x| x.as_str()))
                        == Some("biz-purge-rb")
                })
            }
        },
    )
    .await;
    // 4) 订阅端收到原 run 的终态帧（SSE 不永久挂死），run_status 在宽限后回到非 unfinished。
    //    只认 run_id == biz-purge-rb 的终态帧：同一会话上被 steer-returned 追加入队的
    //    follow-up run 也会有它自己的终态帧（另一 run_id），跳过而非误判——断言强度
    //    不降（原 run 的终态帧若被跳过标记吞掉，这里必然超时失败）。
    let frame = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match bus_rx.recv().await {
                Some(ev)
                    if matches!(
                        &ev,
                        wire::SseEvent::RunInterrupted { run_id, .. } if run_id == "biz-purge-rb"
                    ) =>
                {
                    break ev;
                }
                Some(ev) if is_terminal_sse(&ev) => continue,
                Some(_) => continue,
                None => panic!("bus 提前关闭"),
            }
        }
    })
    .await;
    assert!(
        matches!(frame, Ok(wire::SseEvent::RunInterrupted { .. })),
        "回滚后订阅端必须收到原 run 的 RunInterrupted 终态帧（未被跳过标记吞）：{frame:?}"
    );
    // 收敛判据：原 run 终态 + 若被 steer-returned 追加了 follow-up，它也会正常收尾
    //（`followup_terminates: true`）——两者都终态后 run_status 必须回到非 unfinished。
    wait_until(
        "回滚后 run_status 不永久卡 unfinished",
        Duration::from_secs(3),
        || {
            let c = control.clone();
            async move { matches!(c.run_status(tenant, session).await, Ok(st) if !st.unfinished) }
        },
    )
    .await;

    // 5) 移除 trigger 后重试 purge 可正常完成硬删（可重入验证）。
    purge_svc
        .purge(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("移除 trigger 后重试 purge 应成功：{e}"));
    assert!(!session_row_present(&fx, session).await);
    assert_eq!(
        native_table_count_for_session(
            &stores,
            "SELECT COUNT(*) FROM adk_native_steer_inbox WHERE session_id = $1",
            session
        )
        .await,
        0,
        "真正删除成功后派生 steer 行清零"
    );

    if let Some(w) = &node.worker {
        w.shutdown(Duration::from_secs(5)).await;
    }
    drop(purge_svc);
    drop(node);
    fx.cleanup().await;
}
