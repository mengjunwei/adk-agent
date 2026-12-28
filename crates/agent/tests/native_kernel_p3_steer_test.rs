//! P3 原生内核 steer 生产化收尾（M-P1-4①②③）：
//! ① `dispatched` 判活按 `durable_run_id:lease_epoch`——崩溃接管（epoch+1）后旧
//!    dispatched 行立即视为 stale 可回收，`steer_reclaim_after` 量级内重投送达模型；
//! ② 回收与「无活跃 run 会话滞留 pending 兜底转 follow-up」纳入常驻 reconcile 口径；
//! ③ Returned/滞留转投走与 `POST /run` 相同的 `session:{id}` 跨链准入锁路径，
//!    `steer-returned:{steer_id}` 幂等键防双建 run；全程 `SteeringMarker` 去重零重复投递。
//!
//! 全离线脚本假模型，零外部 LLM API、零 Redis/Docker。旧代码必红点见各用例注释。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, OnConflict, RunState};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_session::SessionService as _;
use agent::native_kernel::NativeKernelConfig;
use harness::*;

/// 读 steer 行状态（None = 行不存在）。
async fn steer_status(pool: &sqlx::SqlitePool, steer_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT status FROM adk_native_steer_inbox WHERE steer_id = $1")
        .bind(steer_id)
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| panic!("steer status 查询失败：{e}"))
}

/// 读 steer 行的 `dispatched_run_id` 领取引用。
async fn steer_dispatch_ref(pool: &sqlx::SqlitePool, steer_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT dispatched_run_id FROM adk_native_steer_inbox WHERE steer_id = $1",
    )
    .bind(steer_id)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| panic!("steer ref 查询失败：{e}"))
}

/// 直接 INSERT 一条 `pending` steer（常驻兜底面的构造入口——`control.steer` 要求
/// 活跃 run，兜底场景正是无活跃 run）。
async fn insert_pending_steer(
    pool: &sqlx::SqlitePool,
    app: &str,
    user: &str,
    session: &str,
    text: &str,
) -> String {
    let id = uuid::Uuid::now_v7().to_string();
    sqlx::query(
        "INSERT INTO adk_native_steer_inbox \
         (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
         VALUES ($1, $2, $3, $4, $5, 'pending', $6)",
    )
    .bind(&id)
    .bind(app)
    .bind(user)
    .bind(session)
    .bind(text)
    .bind(chrono::Utc::now().timestamp_micros())
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert pending steer：{e}"));
    id
}

/// 直接 INSERT 一条超期 `dispatched` 残留行（kill -9 无主残留的确定性构造：
/// 无 marker、领取引用 = 旧 attempt、dispatched_at 超期）。
async fn insert_dispatched_leftover(
    pool: &sqlx::SqlitePool,
    app: &str,
    user: &str,
    session: &str,
    text: &str,
    dispatched_ref: &str,
    dispatched_at_us: i64,
) -> String {
    let id = uuid::Uuid::now_v7().to_string();
    sqlx::query(
        "INSERT INTO adk_native_steer_inbox \
         (steer_id, app_name, user_id, session_id, text, status, created_at_us, dispatched_at_us, dispatched_run_id) \
         VALUES ($1, $2, $3, $4, $5, 'dispatched', $6, $7, $8)",
    )
    .bind(&id)
    .bind(app)
    .bind(user)
    .bind(session)
    .bind(text)
    .bind(dispatched_at_us)
    .bind(dispatched_at_us)
    .bind(dispatched_ref)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert dispatched leftover：{e}"));
    id
}

/// 会话事件里带 SteeringMarker 的 user 事件数。
async fn steering_marker_count(
    fx: &ClusterFixture,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    session: uuid::Uuid,
) -> usize {
    let identity =
        agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("identity: {e}"));
    let sess = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("sess: {e}"));
    sess.events()
        .all()
        .iter()
        .filter(|e| e.actions.steering.is_some())
        .count()
}

// ---------------------------------------------------------------------------
// ① dispatched 判活按 epoch：崩溃接管（epoch+1）后旧 dispatched 行立即回收重投
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p3_stale_dispatched_reclaimed_by_epoch_takeover_and_delivered_once() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let toolset = build_registry(vec![Arc::new(SlowEchoTool {
        delay: Duration::from_millis(2000),
        started: Arc::clone(&started),
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let payload = "P3-EPOCH-STEER-PAYLOAD-7";
    // 4 支脚本：attempt1 首请求 fn_call；attempt2 恢复后首请求 fn_call（保持活跃等
    // steer 送达）、送达后请求 text final；第 4 支兜底富余。
    let llm = Arc::new(ScriptedLlm::new(
        "p3-steer-epoch",
        vec![
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"v": 1})),
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"v": 2})),
            ScriptedResponse::text("steered-final"),
            ScriptedResponse::text("surplus"),
        ],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = NativeKernelConfig {
        // steer_reclaim_after 压到 1s：验收口径「steer_reclaim_after（默认 30s）量级」
        // 的等比缩影；lease_ttl 900ms 保证接管窗口可测。
        steer_reclaim_after: Duration::from_secs(1),
        lease_ttl: Duration::from_millis(900),
        poll_interval: Duration::from_millis(30),
        max_attempts: 5,
        ..simple_cfg()
    };
    let stores = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores.clone(), models.clone(), true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);

    let input = run_input("biz-p3-epoch", "先做慢工具");
    let sub = control_b
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("attempt1 慢工具开始", Duration::from_secs(10), || {
        let s = Arc::clone(&started);
        async move { s.load(std::sync::atomic::Ordering::SeqCst) }
    })
    .await;
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite pool"))
        .clone();

    // 强杀执行 worker（kill -9 进程内模拟）→ 共享库上原节点立即重启为新 worker。
    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    let node_a2 = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    // 新 attempt（epoch+1）接管同一 durable run：run 行 state=Running 且 epoch=2。
    wait_until(
        "attempt2（epoch 2）接管",
        Duration::from_secs(15),
        || {
            let runs = stores.inner_runs.clone();
            let id = sub.durable_run_id.clone();
            async move {
                matches!(
                    runs.get(&id).await,
                    Ok(Some(r)) if r.attempt >= 2 && r.lease_epoch >= 2 && r.state == RunState::Running
                )
            }
        },
    )
    .await;

    // 生产 kill -9 形态的确定性等价物：执行 worker 被强杀时进程内一切任务（含桥的
    // outcome 等待 task）随之消失，dispatched 行成为无主残留——此处以「无 marker、
    // 领取引用 = 旧 attempt (`durable:1`)、超期 dispatched_at」的行精确构造该状态
    // （进程内 abort 会经 SteeringInbox::close 触发 Returned→follow-up 路径，那是
    // 另一条已在 p3_idle 用例覆盖的闭环，与 epoch 回收判据正交）。
    let leftover = insert_dispatched_leftover(
        &pool,
        &tenant.to_string(),
        &owner.to_string(),
        &session.to_string(),
        payload,
        &format!("{}:1", sub.durable_run_id),
        chrono::Utc::now().timestamp_micros() - 5_000_000,
    )
    .await;

    // 旧代码此处必红：桥 tick 回收判据只看 `state == Running` → 永久跳过（QA 实测
    // 滞留 169s+ 直至 run 结束），行永久滞留 dispatched，模型永远收不到 payload。
    // 新代码按 epoch 判活（记录 :1 ≠ 当前行 epoch 2）→ `steer_reclaim_after`（此处
    // 1s）量级内立即回收重投，attempt2 桥送达模型安全点。
    let reclaim_started = std::time::Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut delivered_seen = false;
    while tokio::time::Instant::now() < deadline {
        let st = steer_status(&pool, &leftover).await.unwrap_or_default();
        let seen = llm.requests().iter().any(|req| {
            req.contents.iter().any(|c| {
                c.parts.iter().any(|p| match p {
                    adk_core::Part::Text { text } => text.contains(payload),
                    _ => false,
                })
            })
        });
        if st == "delivered" && seen {
            delivered_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        delivered_seen,
        "旧 attempt 的 dispatched 行未被 epoch 判活回收重投（旧代码滞留 169s+）：st={:?} refr={:?}",
        steer_status(&pool, &leftover).await,
        steer_dispatch_ref(&pool, &leftover).await
    );
    let reclaim_elapsed = reclaim_started.elapsed();
    assert!(
        reclaim_elapsed < Duration::from_secs(10),
        "回收重投必须在 steer_reclaim_after 量级内收敛（窗口 1s + 投递），实际 {reclaim_elapsed:?}"
    );
    // 零重复投递：SteeringMarker user 事件恰 1 条。
    assert_eq!(
        steering_marker_count(&fx, tenant, owner, session).await,
        1,
        "接管重投后带 marker 的 user 事件恰 1 条（去重）"
    );

    let rec = stores
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("missing"));
    assert_eq!(
        rec.lease_epoch, 2,
        "接管后的当前 epoch 为 2（回收判据依据）"
    );

    if let Some(w) = node_a2.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ② 无活跃 run 会话滞留 pending steer：常驻 reconcile 兜底转 follow-up（幂等）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p3_pending_steer_without_active_run_converts_to_followup_idempotently() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let payload = "P3-IDLE-PENDING-STEER-9";
    let llm = Arc::new(ScriptedLlm::new(
        "p3-idle-followup",
        vec![ScriptedResponse::text("followup-done")],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let control = fx.node_control(&cfg, stores.clone());
    let mut bus = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite pool"))
        .clone();

    // 无活跃 run：滞留 pending（旧代码此处必红——行永久 pending，永不被拉取）。
    let steer_id = insert_pending_steer(
        &pool,
        &tenant.to_string(),
        &owner.to_string(),
        &session.to_string(),
        payload,
    )
    .await;
    assert_eq!(
        steer_status(&pool, &steer_id).await.as_deref(),
        Some("pending")
    );

    let (reclaimed, converted) = control
        .reconcile_steer_hygiene()
        .await
        .unwrap_or_else(|e| panic!("hygiene: {e}"));
    assert_eq!(reclaimed, 0, "无 dispatched 行：回收 0");
    assert_eq!(converted, 1, "滞留 pending 兜底转 follow-up 恰 1 条");
    assert_eq!(
        steer_status(&pool, &steer_id).await.as_deref(),
        Some("followup_enqueued"),
        "转投后行状态 followup_enqueued"
    );

    // follow-up run 入队（幂等键 steer-returned:{steer_id}）且被 worker 跑完：
    // 用户 turn = steer 文本，不以 SteeringMarker 形态重复落库。
    let queue = cfg.queue.clone();
    wait_until(
        "follow-up run 入队并跑完",
        Duration::from_secs(15),
        || {
            let runs_store = stores.inner_runs.clone();
            let queue = queue.clone();
            async move {
                let list = runs_store
                    .list(
                        adk_core::RunFilter::default()
                            .queue(queue)
                            .session_id(session.to_string()),
                    )
                    .await
                    .unwrap_or_default();
                !list.is_empty() && list.iter().all(|r| r.state == RunState::Completed)
            }
        },
    )
    .await;
    let runs = stores
        .inner_runs
        .list(
            adk_core::RunFilter::default()
                .queue(cfg.queue.clone())
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list: {e}"));
    assert_eq!(runs.len(), 1, "follow-up run 恰入队 1 条");
    let _ = collect_until_terminal(&mut bus, Duration::from_millis(500)).await;
    assert_eq!(
        steering_marker_count(&fx, tenant, owner, session).await,
        0,
        "兜底转投走普通 user turn，绝不以 SteeringMarker 重复投递"
    );
    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let sess = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("sess: {e}"));
    let user_rows = sess
        .events()
        .all()
        .iter()
        .filter(|e| {
            e.author == "user"
                && e.llm_response.content.as_ref().is_some_and(|c| {
                    c.parts.iter().any(
                        |p| matches!(p, adk_core::Part::Text { text } if text.contains(payload)),
                    )
                })
        })
        .count();
    assert!(user_rows >= 1, "follow-up 用户 turn 含 steer 文本");

    // 重复 reconcile 幂等：无新增 run。
    let (_, converted2) = control
        .reconcile_steer_hygiene()
        .await
        .unwrap_or_else(|e| panic!("hygiene2: {e}"));
    assert_eq!(converted2, 0, "已转投行不在重复处理");
    // 幂等键防双建：行被人回置 pending（模拟重试/并发转投），幂等键命中既有 run。
    sqlx::query("UPDATE adk_native_steer_inbox SET status = 'pending' WHERE steer_id = $1")
        .bind(&steer_id)
        .execute(&pool)
        .await
        .unwrap_or_else(|e| panic!("reset pending: {e}"));
    let (_, converted3) = control
        .reconcile_steer_hygiene()
        .await
        .unwrap_or_else(|e| panic!("hygiene3: {e}"));
    assert_eq!(converted3, 1, "重置 pending 后再次转投（幂等键路径）");
    let runs_after = stores
        .inner_runs
        .list(
            adk_core::RunFilter::default()
                .queue(cfg.queue.clone())
                .session_id(session.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("list2: {e}"));
    assert_eq!(
        runs_after.len(),
        1,
        "同幂等键重复转投绝不双建 run（steer-returned:{steer_id} 唯一索引）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ③ marker 去重：已投递（marker 在会话）但状态更新丢失的行被 reconcile 收敛为
//    delivered，绝不重投
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p3_reconcile_marks_already_delivered_steer_without_redelivery() {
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
    let payload = "P3-DEDUP-STEER-3";
    let llm = Arc::new(ScriptedLlm::new(
        "p3-dedup",
        vec![
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"v": 1})),
            ScriptedResponse::text("done"),
        ],
    ));
    let models: Arc<dyn agent::native_kernel::NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores.clone(), models, true, None);
    let control = fx.node_control(&cfg, stores.clone());
    let mut bus = control
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite pool"))
        .clone();

    let input = run_input("biz-p3-dedup", "慢工具 + steer");
    let sub = control
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("慢工具开始", Duration::from_secs(10), || {
        let s = Arc::clone(&started);
        async move { s.load(std::sync::atomic::Ordering::SeqCst) }
    })
    .await;
    let steer_id = control
        .steer(tenant, owner, session, payload.to_string(), Vec::new())
        .await
        .unwrap_or_else(|e| panic!("steer: {e}"));
    // M-P1-4② 领取引用锚（旧代码必红：写裸 durable_run_id，无 `:epoch` 后缀）：
    // 活跃 attempt（epoch 1）领取后 `dispatched_run_id` 必为 `durable:1`。
    wait_until("steer 被 attempt 领取", Duration::from_secs(5), || {
        let pool = pool.clone();
        let steer_id = steer_id.clone();
        let sub = sub.durable_run_id.clone();
        async move {
            steer_dispatch_ref(&pool, &steer_id).await.as_deref()
                == Some(format!("{sub}:1").as_str())
        }
    })
    .await;
    let events = collect_until_terminal(&mut bus, Duration::from_secs(15)).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, wire::SseEvent::RunFinished { .. })),
        "run 正常完成：{events:?}"
    );
    wait_until("steer 行 delivered", Duration::from_secs(5), || {
        let pool = pool.clone();
        let steer_id = steer_id.clone();
        async move { steer_status(&pool, &steer_id).await.as_deref() == Some("delivered") }
    })
    .await;
    assert_eq!(steering_marker_count(&fx, tenant, owner, session).await, 1);
    let requests_before = llm.requests().len();

    // 模拟「投递成功但状态更新丢失/崩溃前残留 dispatched」：行回置 dispatched 且超期。
    sqlx::query(
        "UPDATE adk_native_steer_inbox \
         SET status = 'dispatched', dispatched_at_us = $1 WHERE steer_id = $2",
    )
    .bind(chrono::Utc::now().timestamp_micros() - 60_000_000i64)
    .bind(&steer_id)
    .execute(&pool)
    .await
    .unwrap_or_else(|e| panic!("reset dispatched: {e}"));

    // 旧代码必红：无活跃 attempt 时无人处理该行（永久滞留 dispatched）；新代码常驻
    // 口径按 marker 去重收敛为 delivered，绝不重投。
    let (reclaimed, converted) = control
        .reconcile_steer_hygiene()
        .await
        .unwrap_or_else(|e| panic!("hygiene: {e}"));
    assert_eq!(converted, 0, "已投递行绝不转 follow-up");
    let _ = reclaimed;
    assert_eq!(
        steer_status(&pool, &steer_id).await.as_deref(),
        Some("delivered"),
        "marker 在会话历史的 dispatched 行被 reconcile 收敛为 delivered（旧代码滞留 dispatched）"
    );
    assert_eq!(
        steering_marker_count(&fx, tenant, owner, session).await,
        1,
        "零重复投递：marker 恰 1 条"
    );
    assert_eq!(
        llm.requests().len(),
        requests_before,
        "去重收敛不触发任何新模型调用"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
