//! P2 前置运维面（agent 层）：`adk_runs` 按 queue 显式过滤的终态行分批 GC 隔离、
//! `context_usage` 七桶 breakdown 补齐、批删派生行清理。全离线假模型。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Enqueued, Llm, NewRun, OnConflict, UsageMetadata};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::NativeStores;
use harness::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 夹具辅助
// ---------------------------------------------------------------------------

/// 在指定队列造一行 run 并把它改成终态 + 回拨 `updated_at_us`。
async fn seed_finished_run(
    stores: &NativeStores,
    queue: &str,
    tenant: Uuid,
    owner: Uuid,
    session: Option<Uuid>,
    state: &str,
    age_secs: i64,
) -> String {
    let mut nb = NewRun::new(
        queue,
        tenant.to_string(),
        owner.to_string(),
        agent::native_kernel::NATIVE_TARGET,
        serde_json::json!({"run_id": Uuid::now_v7().to_string(), "text": "seed"}),
    )
    .with_max_attempts(3);
    if let Some(s) = session {
        nb = nb.with_session_id(s.to_string());
    }
    let rec = match stores
        .inner_runs
        .enqueue(nb)
        .await
        .unwrap_or_else(|e| panic!("enqueue: {e}"))
    {
        Enqueued::Created(r) | Enqueued::Existing(r) => r,
        Enqueued::Rejected { blocking_run_id } => {
            panic!("seed 不应被拒：{blocking_run_id}")
        }
    };
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    let cutoff = chrono::Utc::now().timestamp_micros() - age_secs * 1_000_000;
    sqlx::query("UPDATE adk_runs SET state = $1, updated_at_us = $2 WHERE run_id = $3")
        .bind(state)
        .bind(cutoff)
        .bind(&rec.run_id)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("回拨终态时间失败：{e}"));
    rec.run_id
}

async fn run_exists(stores: &NativeStores, run_id: &str) -> bool {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adk_runs WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("count: {e}"));
    n > 0
}

async fn total_runs(stores: &NativeStores, queue: &str) -> i64 {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    sqlx::query_scalar("SELECT COUNT(*) FROM adk_runs WHERE queue = $1")
        .bind(queue)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("count: {e}"))
}

// ---------------------------------------------------------------------------
// ① A3：GC 只清本队列过保留期的终态行（`tasks` / `attended` 绝不误删）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_gc_finished_runs_only_touches_native_queue_expired_terminal() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let control = fx.node_control(&cfg, stores.clone());

    // 三条队列 × 过期/未过期 × 终态/非终态
    let native_expired = seed_finished_run(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        None,
        "completed",
        8 * 24 * 3600,
    )
    .await;
    let native_fresh =
        seed_finished_run(&stores, &cfg.queue, tenant, owner, None, "completed", 60).await;
    let native_failed_expired = seed_finished_run(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        None,
        "failed",
        8 * 24 * 3600,
    )
    .await;
    let native_running_expired = seed_finished_run(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        None,
        "running",
        8 * 24 * 3600,
    )
    .await;
    let legacy_expired = seed_finished_run(
        &stores,
        "attended",
        tenant,
        owner,
        None,
        "completed",
        30 * 24 * 3600,
    )
    .await;
    let tasks_expired = seed_finished_run(
        &stores,
        "tasks",
        tenant,
        owner,
        None,
        "completed",
        30 * 24 * 3600,
    )
    .await;

    let deleted = control
        .gc_finished_runs()
        .await
        .unwrap_or_else(|e| panic!("gc: {e}"));
    assert_eq!(
        deleted, 2,
        "只删 native 过期终态 2 行（completed+failed）：{deleted}"
    );

    assert!(
        !run_exists(&stores, &native_expired).await,
        "native 过期 completed 必删"
    );
    assert!(
        !run_exists(&stores, &native_failed_expired).await,
        "native 过期 failed 必删"
    );
    assert!(
        run_exists(&stores, &native_fresh).await,
        "native 未过期行必须保留"
    );
    assert!(
        run_exists(&stores, &native_running_expired).await,
        "非终态（running）行绝不能被 GC（即使时间很老）"
    );
    assert!(
        run_exists(&stores, &legacy_expired).await,
        "legacy `attended` 队列绝不能被清（框架 prune 误删面 = 本测试的旧代码必红锚）"
    );
    assert!(
        run_exists(&stores, &tasks_expired).await,
        "goal/subagent `tasks` 队列绝不能被清"
    );
    assert_eq!(
        total_runs(&stores, "attended").await,
        1,
        "attended 队列行数不变"
    );
    assert_eq!(total_runs(&stores, "tasks").await, 1, "tasks 队列行数不变");

    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ② A3：分批（LIMIT 500）+ 单轮上限
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_gc_finished_runs_batches_with_limit_and_round_cap() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();

    // 1200 行过期终态：单轮上限 2 批 × 500 = 1000，余量留给下一轮。
    for _ in 0..1200 {
        seed_finished_run(
            &stores,
            &cfg.queue,
            tenant,
            owner,
            None,
            "completed",
            8 * 24 * 3600,
        )
        .await;
    }
    assert_eq!(total_runs(&stores, &cfg.queue).await, 1200);

    let first = stores
        .steer
        .gc_finished_runs(&cfg.queue, chrono::Utc::now().timestamp_micros(), 2)
        .await
        .unwrap_or_else(|e| panic!("gc1: {e}"));
    assert_eq!(first, 1000, "单轮上限 2 批 × 500：{first}");
    let second = stores
        .steer
        .gc_finished_runs(&cfg.queue, chrono::Utc::now().timestamp_micros(), 2)
        .await
        .unwrap_or_else(|e| panic!("gc2: {e}"));
    assert_eq!(second, 200, "余量由下一轮收尾：{second}");
    assert_eq!(total_runs(&stores, &cfg.queue).await, 0, "最终清空");
    // 删完后继续调用是幂等零操作
    let third = stores
        .steer
        .gc_finished_runs(&cfg.queue, chrono::Utc::now().timestamp_micros(), 2)
        .await
        .unwrap_or_else(|e| panic!("gc3: {e}"));
    assert_eq!(third, 0, "已清空后幂等");

    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ③ A3：native 关闭时 GC 零动作（绝不在 native 关闭时运行）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_gc_finished_runs_is_noop_when_native_disabled() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let stores = fx.stores().await;
    let mut cfg = simple_cfg();
    cfg.enabled = false;
    let control = fx.node_control(&cfg, stores.clone());

    let expired = seed_finished_run(
        &stores,
        &cfg.queue,
        tenant,
        owner,
        None,
        "completed",
        8 * 24 * 3600,
    )
    .await;
    let deleted = control
        .gc_finished_runs()
        .await
        .unwrap_or_else(|e| panic!("gc: {e}"));
    assert_eq!(deleted, 0, "native 关闭时必须零动作");
    assert!(run_exists(&stores, &expired).await, "native 关闭时绝不删行");

    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ④ A4：`context_usage` 携带七桶 breakdown（legacy 同源同口径）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_context_usage_carries_seven_bucket_breakdown() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let mut resp =
        adk_core::LlmResponse::new(adk_core::Content::new("model").with_text("done-with-usage"));
    resp.turn_complete = true;
    resp.usage_metadata = Some(UsageMetadata {
        prompt_token_count: 120,
        candidates_token_count: 30,
        total_token_count: 150,
        ..Default::default()
    });
    let llm = Arc::new(ScriptedLlm::new(
        "p2-breakdown",
        vec![ScriptedResponse::response(resp)],
    ));
    let models = Arc::new(MapModelProvider::with_default(llm as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores, models, true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);
    let mut bus_b = control_b
        .subscribe_session(session)
        .await
        .unwrap_or_else(|e| panic!("sub: {e}"));

    control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("biz-p2-breakdown", "来一发"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let events = collect_until_terminal(&mut bus_b, Duration::from_secs(20)).await;

    let usage = events
        .iter()
        .find_map(|e| match e {
            wire::SseEvent::ContextUsage {
                used,
                window,
                breakdown,
            } => Some((*used, *window, breakdown.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("必须有 context_usage 帧：{events:?}"));
    assert_eq!(usage.0, 150, "used = provider usage 总量");
    assert_eq!(
        usage.2.len(),
        7,
        "七桶分解必须齐（legacy 同源）：{:?}",
        usage.2
    );
    assert!(
        usage.2.iter().any(|i| i.chars > 0),
        "至少一桶非零（测量确实跑了）：{:?}",
        usage.2
    );
    // 桶 source key 稳定（前端按 key 映射文案）
    for key in [
        "system_prompt",
        "tool_prompt",
        "system_tool_schemas",
        "mcp_tool_schemas",
        "messages",
    ] {
        assert!(
            usage.2.iter().any(|i| i.source == key),
            "缺桶 {key}：{:?}",
            usage.2
        );
    }

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// ⑤ A2：批删派生行清理（`delete_tenant` / `delete_account` 批删路径的 native 侧）
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_batch_hard_delete_cleans_native_derived_rows_for_every_session() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let s1 = fx.session(tenant, owner).await;
    let s2 = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = simple_cfg();
    let control = fx.node_control(&cfg, stores.clone());

    // 造派生行：steer 收件箱 + 框架 approval pending。
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    for (sid, tag) in [(s1, "a"), (s2, "b")] {
        // steer 收件箱派生行（`SteerInboxStore::enqueue` 是 crate 内部面，此处直写同形行）
        sqlx::query(
            "INSERT INTO adk_native_steer_inbox \
             (steer_id, app_name, user_id, session_id, text, status, created_at_us) \
             VALUES ($1, $2, $3, $4, $5, 'pending', $6)",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(tenant.to_string())
        .bind(owner.to_string())
        .bind(sid.to_string())
        .bind(format!("steer-{tag}"))
        .bind(chrono::Utc::now().timestamp_micros())
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("steer 行写入失败：{e}"));
        let scope =
            adk_core::ApprovalScope::new(tenant.to_string(), owner.to_string(), sid.to_string());
        let req = adk_core::ToolConfirmationRequest {
            tool_name: "shell".into(),
            function_call_id: Some(format!("call-{tag}")),
            args: serde_json::json!({"command": "ls"}),
            acting: None,
            origin: None,
            evidence: Vec::new(),
        };
        stores
            .approvals
            .record_pending(&scope, &req)
            .await
            .unwrap_or_else(|e| panic!("record_pending: {e}"));
    }

    let pairs: Vec<(Uuid, Uuid)> = vec![(tenant, s1), (tenant, s2)];
    // before：可取消动作（幂等）
    control
        .hard_delete_sessions_cleanup(&pairs)
        .await
        .unwrap_or_else(|e| panic!("before: {e}"));
    // 业务侧删除（等价 delete_tenant / delete_account 事务里的 DELETE FROM sessions）
    db_entities::sessions::Entity::delete_many()
        .filter(db_entities::sessions::Column::TenantId.eq(tenant))
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("del sessions: {e}"));
    // after：物理清 native 派生行
    control
        .post_hard_delete_sessions_cleanup(&pairs)
        .await
        .unwrap_or_else(|e| panic!("after: {e}"));

    for sid in [s1, s2] {
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM adk_native_steer_inbox WHERE session_id = $1")
                .bind(sid.to_string())
                .fetch_one(pool)
                .await
                .unwrap_or_else(|e| panic!("count steer: {e}"));
        assert_eq!(n, 0, "steer 收件箱必须零孤儿行：{sid}");
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM adk_approval_pending WHERE session_id = $1")
                .bind(sid.to_string())
                .fetch_one(pool)
                .await
                .unwrap_or_else(|e| panic!("count pending: {e}"));
        assert_eq!(n, 0, "框架 adk_approval_pending 必须零孤儿行：{sid}");
    }

    // 幂等：重复 after 不报错不复活
    control
        .post_hard_delete_sessions_cleanup(&pairs)
        .await
        .unwrap_or_else(|e| panic!("after2: {e}"));

    fx.cleanup().await;
}
