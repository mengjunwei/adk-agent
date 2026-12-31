//! P2-B 节点亲和 + 工作区租约（集群批次 2 设计 §2.1/§2.2）executor 层验收：
//! ① B1 claim 后回队：非宿主节点 claim 后判宿主健在 → 围栏 wait 回队
//!    （`Waiting`、attempt 不烧、lease_owner 释放）；宿主失联 → 本地接管完成。
//! ② B1 互回队活锁负例（P2-D 矩阵 F2 格离线锚）：宿主=本节点/无登记/宿主行
//!    缺失三种形态全部本地执行——绝不自回队、绝不向失联宿主回队（回队只指向
//!    心跳新鲜的登记宿主，本 worker 或 replica 一拍认领，无乒乓）。
//! ③ B2 工作区租约在 run 链内联：他节点持有租约时本节点 run 在有界等待窗内
//!    接管（holder TTL 过期抢占，设计 §2.2④ 同构）；完成路径 guard Drop 释放
//!    租约行（refs 归零 release）。
//!
//! 全离线：ScriptedLlm 假模型 + 临时 SQLite stores + InMemoryLeaseStore +
//! fake `RunWorkspace`（亲和读面直控）；executor 手动 claim/execute（不起
//! worker 循环——判定确定性与超时无耦合）。B2 的 refs 共享/超限 Requeue/
//! lost 判定细分面在 workspace_lease.rs 单元测试。
#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{DurableRunStore, LeaseStore, NewRun, RunState};
use adk_server::background::{WorkflowExecutor, WorkflowState};
use agent::native_kernel::{NATIVE_TARGET, NativeExecutor, SliceRunStore, native_directive_kind};
use agent::{AgentDeps, RunWorkspace, WorkspaceAffinity};
use harness::*;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 亲和读面可编程的 fake `RunWorkspace`（acquire/finish/release 零行为）。
struct FakeWorkspace(std::sync::Mutex<WorkspaceAffinity>);

#[async_trait::async_trait]
impl RunWorkspace for FakeWorkspace {
    async fn acquire(
        &self,
        _session_id: &str,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> util::AppResult<()> {
        Ok(())
    }

    async fn finish(&self, _session_id: &str, _run_label: &str) {}

    fn release(&self, _session_id: &str) {}

    async fn workspace_affinity(&self, _session_id: &str) -> WorkspaceAffinity {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// nodes 表行（P5 自注册面形态——活性按心跳新鲜度）。
async fn seed_node(db: &db_core::Database, node: &str, heartbeat_age_secs: i64) {
    let now = chrono::Utc::now() - chrono::Duration::seconds(heartbeat_age_secs);
    db_entities::nodes::ActiveModel {
        node_id: Set(Uuid::parse_str(node).unwrap_or_else(|e| panic!("node uuid: {e}"))),
        addr: Set(format!("http://{node}:8080")),
        version: Set("test".into()),
        capabilities: Set(Some(serde_json::json!({}))),
        state: Set(2),
        last_heartbeat_at: Set(now),
        joined_at: Set(now),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插 nodes 行失败: {e}"));
}

async fn set_node_heartbeat_age(db: &db_core::Database, node: &str, age_secs: i64) {
    let uuid = Uuid::parse_str(node).unwrap_or_else(|e| panic!("node uuid: {e}"));
    let row = db_entities::nodes::Entity::find_by_id(uuid)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 nodes 行失败: {e}"))
        .unwrap_or_else(|| panic!("nodes 行缺失: {node}"));
    let mut am: db_entities::nodes::ActiveModel = row.into();
    am.last_heartbeat_at = Set(chrono::Utc::now() - chrono::Duration::seconds(age_secs));
    am.update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("更新心跳失败: {e}"));
}

struct Rig {
    executor: Arc<NativeExecutor>,
    slice_runs: Arc<SliceRunStore>,
    db: db_core::Database,
    queue: String,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    /// 脚本假模型句柄（F1 回归：断言 board 通知载荷到达模型上下文）。
    llm: Arc<adk_model::ScriptedLlm>,
    /// DF-1 回归：executor 配置的 poll_interval（回队 not_before=now+poll 的窗宽）。
    poll_interval: Duration,
    fx: ClusterFixture,
}

async fn rig(
    host_affinity: WorkspaceAffinity,
    self_node: &str,
    lease_store: Option<Arc<dyn LeaseStore>>,
) -> Rig {
    rig_with_board(host_affinity, self_node, lease_store, false)
        .await
        .0
}

async fn rig_with_board(
    host_affinity: WorkspaceAffinity,
    self_node: &str,
    lease_store: Option<Arc<dyn LeaseStore>>,
    with_board: bool,
) -> (Rig, Option<Arc<board::BoardStore>>) {
    rig_with_board_poll(
        host_affinity,
        self_node,
        lease_store,
        with_board,
        Duration::from_millis(25),
    )
    .await
}

async fn rig_with_board_poll(
    host_affinity: WorkspaceAffinity,
    self_node: &str,
    lease_store: Option<Arc<dyn LeaseStore>>,
    with_board: bool,
    poll_interval: Duration,
) -> (Rig, Option<Arc<board::BoardStore>>) {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let workspace = Arc::new(FakeWorkspace(std::sync::Mutex::new(host_affinity)));
    let (llm, provider) = scripted_provider(vec![adk_model::ScriptedResponse::text("p2b-ok")]);
    // board 域（F1 回归）：夹具 db 上的 BoardStore（drain_pending 消费面与
    // inject_board_once 同源）。
    let board = with_board.then(|| Arc::new(board::BoardStore::new(fx.db.clone())));
    let mut cfg = simple_cfg();
    cfg.node_identity = Some(self_node.to_string());
    cfg.poll_interval = poll_interval;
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
        board: board.clone(),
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
    let rig = Rig {
        executor,
        slice_runs,
        db: fx.db.clone(),
        queue: cfg.queue.clone(),
        tenant,
        owner,
        session,
        llm,
        poll_interval: cfg.poll_interval,
        fx,
    };
    (rig, board)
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
            "messages": [{"role": "user", "text": "P2B"}],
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

async fn claim(rig: &Rig, worker: &str) -> (adk_core::RunRecord, u64) {
    let claimed = rig
        .slice_runs
        .claim(&rig.queue, worker, Duration::from_secs(60))
        .await
        .unwrap_or_else(|e| panic!("claim: {e}"))
        .unwrap_or_else(|| panic!("run 应可被 claim"));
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
        Err(_) => {
            panic!("execute_durable 30s 未决（await 挂死）");
        }
    }
}

/// 模拟框架 worker 的收尾（`worker.rs:1156-1183`）：execute_durable 返回值 →
/// `runs.finish`（SliceRunStore 翻译指令面）。手动驱动无 worker 循环，收尾由本
/// 镜像承担。
async fn worker_finish(
    rig: &Rig,
    run_id: &str,
    epoch: u64,
    out: &serde_json::Value,
) -> adk_core::RunRecord {
    rig.slice_runs
        .finish(run_id, epoch, adk_core::RunOutcome::Completed(out.clone()))
        .await
        .unwrap_or_else(|e| panic!("worker finish: {e}"))
}

/// 等过 `not_before` 窗（DF-1 后回队行一拍内不可认领）：按剩余毫秒 sleep + 余量。
async fn sleep_past_not_before(at: Option<chrono::DateTime<chrono::Utc>>) {
    if let Some(at) = at {
        let remain = (at - chrono::Utc::now()).num_milliseconds();
        if remain > 0 {
            tokio::time::sleep(Duration::from_millis(remain.unsigned_abs() + 20)).await;
        }
    }
}

/// ① 主线：非宿主节点 claim 后回队（attempt 不烧）→ 宿主失联 → 本地接管完成
/// （全程 attempt=1：回队走 claim_step `Waiting→started=0`，与 EXHAUST 解耦）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn affinity_requeue_to_fresh_host_then_local_takeover_attempt_preserved() {
    let node_a = Uuid::now_v7().to_string();
    let node_b = Uuid::now_v7().to_string();
    let rig = rig(
        WorkspaceAffinity::Host(node_a.clone()),
        &node_b,
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
    )
    .await;
    seed_node(&rig.db, &node_a, 0).await; // 宿主心跳新鲜

    let _run_id = enqueue_run(&rig, "biz-p2b-main").await;
    let (record, epoch) = claim(&rig, "worker-node-b").await;
    assert_eq!(record.attempt, 1, "Queued 首次 claim attempt=1");

    // 非宿主 claim → 回队指令（围栏 wait 已写：Waiting + attempt 不烧 + 租约释放）。
    let t_before = chrono::Utc::now();
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("回队腿 execute 报错: {e}"));
    let t_after = chrono::Utc::now();
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("requeue"),
        "非宿主 claim 必须返回回队指令：{out}"
    );
    let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
    let row = rig
        .slice_runs
        .get(&record.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(row.state, RunState::Waiting, "回队后 run 停靠 Waiting");
    assert_eq!(
        row.attempt, 1,
        "回队绝不烧 attempt（claim_step started=0 口径）"
    );
    assert!(row.lease_owner.is_none(), "wait 必须释放租约行");
    // DF-1：not_before=回队时刻+poll_interval（设计 §2.1②「一拍后可认领」）——
    // 落在 [t_before+poll, t_after+poll] 窗内；严禁 not_before=now（同 worker
    // claim 循环热循环）。
    let not_before = row
        .not_before
        .unwrap_or_else(|| panic!("回队必须设 not_before（DF-1）"));
    let poll = chrono::Duration::from_std(rig.poll_interval)
        .unwrap_or_else(|_| panic!("poll_interval 转换失败"));
    assert!(
        not_before > t_before && not_before >= t_before + poll,
        "DF-1：not_before 必须 = 回队时刻+poll_interval（> now），\
         not_before={not_before} t_before={t_before} poll={:?}",
        rig.poll_interval
    );
    assert!(
        not_before <= t_after + poll,
        "DF-1：not_before 不得超出回队窗（t_after+poll）：\
         not_before={not_before} t_after={t_after} poll={:?}",
        rig.poll_interval
    );

    // DF-1：回队行一拍内不可认领——等过 not_before 窗后再 claim。
    sleep_past_not_before(row.not_before).await;
    // 宿主失联（心跳过期 >30s）→ 本地接管完成（同一 run，attempt 不变）。
    set_node_heartbeat_age(&rig.db, &node_a, 120).await;
    let (record2, epoch2) = claim(&rig, "worker-node-b-again").await;
    assert_eq!(record2.run_id, record.run_id, "同一 run 被再认领");
    assert_eq!(
        (record2.attempt, epoch2),
        (1, epoch + 1),
        "Waiting 再 claim：attempt 不变（started=0）、epoch+1（围栏）"
    );
    let out = execute(&rig, &record2.run_id)
        .await
        .unwrap_or_else(|e| panic!("接管腿 execute 报错: {e}"));
    assert_eq!(native_directive_kind(&out), None, "完成路径无指令：{out}");
    let _ = worker_finish(&rig, &record2.run_id, epoch2, &out).await;
    let row = rig
        .slice_runs
        .get(&record2.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(row.state, RunState::Completed, "接管腿本地执行完成");
    assert_eq!(
        row.attempt, 1,
        "全程 attempt=1（回队+接管零烧 attempt，EXHAUST 解耦）"
    );
    rig.fx.cleanup().await;
}

/// ③ DF-1 回归锁（QA P2-D 矩阵 F12-D1）：亲和回队 `not_before=now+poll_interval`
/// ——回队后一拍内同 worker 再 claim 必须落空（禁止 `not_before=now` 热循环：
/// 非宿主节点对已登记宿主项目 3ms 一拍、7.38s 内 lease_epoch 飙到 579）。
/// 窗口内连续 claim 全 None（离线等价于 QA 真机「3 节点稳态 epoch 小值」：
/// 窗口内零再认领 → lease_epoch 不涨），窗过期后恰一次认领成功且 attempt 不烧。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn affinity_requeue_not_before_delayed_by_poll_interval_no_hot_loop() {
    let node_a = Uuid::now_v7().to_string();
    let node_b = Uuid::now_v7().to_string();
    let poll_interval = Duration::from_millis(300);
    let (rig, _) = rig_with_board_poll(
        WorkspaceAffinity::Host(node_a.clone()),
        &node_b,
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        false,
        poll_interval,
    )
    .await;
    seed_node(&rig.db, &node_a, 0).await; // 宿主心跳新鲜

    let _run_id = enqueue_run(&rig, "biz-df1-backoff").await;
    let (record, epoch) = claim(&rig, "worker-node-b").await;
    assert_eq!(record.attempt, 1);

    let t_before = chrono::Utc::now();
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("回队腿 execute 报错: {e}"));
    let t_after = chrono::Utc::now();
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("requeue"),
        "非宿主 claim 必须返回回队指令：{out}"
    );
    let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
    let row = rig
        .slice_runs
        .get(&record.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(row.state, RunState::Waiting);
    let not_before = row
        .not_before
        .unwrap_or_else(|| panic!("回队必须设 not_before（DF-1）"));
    let poll =
        chrono::Duration::from_std(poll_interval).unwrap_or_else(|_| panic!("poll 转换失败"));
    assert!(
        not_before >= t_before + poll && not_before <= t_after + poll,
        "DF-1：not_before 必须 = 回队时刻+poll_interval：\
         not_before={not_before} t_before={t_before} t_after={t_after} poll={poll:?}"
    );

    // 窗口内热循环探针：同 worker 立即连续 claim 全落空——还原 not_before=now
    // 时首探即 Some（红：热循环 + epoch 飙升）。
    let mut attempts_in_window = 0u32;
    while chrono::Utc::now() + chrono::Duration::milliseconds(40) < not_before {
        let claimed = rig
            .slice_runs
            .claim(&rig.queue, "worker-node-b-hot", Duration::from_secs(60))
            .await
            .unwrap_or_else(|e| panic!("claim: {e}"));
        assert!(
            claimed.is_none(),
            "DF-1：not_before 窗内不得被再认领（一拍后可认领）：{claimed:?}"
        );
        attempts_in_window += 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        attempts_in_window > 0,
        "窗口内探针至少跑过一次（poll_interval={poll_interval:?} 足够宽）"
    );
    // 窗口内零认领 → lease_epoch 不涨（热循环否定）。
    let cur = rig
        .slice_runs
        .get(&record.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(
        cur.lease_epoch, epoch,
        "DF-1：窗口内 lease_epoch 不得上涨（零再认领=零热循环）"
    );
    assert_eq!(cur.attempt, 1, "窗口内零 attempt 消耗");

    // 窗过期后可认领：恰一次认领成功，attempt 不烧（Waiting→started=0）、epoch+1。
    sleep_past_not_before(Some(not_before)).await;
    let (record2, epoch2) = claim(&rig, "worker-node-b-again").await;
    assert_eq!(record2.run_id, record.run_id, "窗过期后同一 run 可再认领");
    assert_eq!(
        (record2.attempt, epoch2),
        (1, epoch + 1),
        "一拍后认领：attempt 不烧、epoch 仅 +1（非热循环）"
    );
    rig.fx.cleanup().await;
}

/// ② F2 格互回队活锁负例：宿主=本节点 / 无登记 / 登记宿主行缺失（从未注册的
/// 僵尸身份）三形态全部本地执行——绝不自回队、绝不向不可达宿主回队（回队只
/// 指向心跳新鲜的登记宿主；两节点各自面对非新鲜宿主都本地接管，无乒乓）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn affinity_self_host_and_unregistered_and_gone_host_execute_locally_no_requeue() {
    let self_node = Uuid::now_v7().to_string();
    // 形态 A：宿主=本节点（绝不自回队——互回队活锁的第一硬线）。
    {
        let rig = rig(
            WorkspaceAffinity::Host(self_node.clone()),
            &self_node,
            Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        )
        .await;
        let _run_id = enqueue_run(&rig, "biz-p2b-self").await;
        let (record, epoch) = claim(&rig, "worker-a").await;
        let out = execute(&rig, &record.run_id)
            .await
            .unwrap_or_else(|e| panic!("self-host execute: {e}"));
        let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
        assert_eq!(native_directive_kind(&out), None, "自宿主绝不回队：{out}");
        let row = rig
            .slice_runs
            .get(&record.run_id)
            .await
            .unwrap_or_else(|e| panic!("get: {e}"))
            .unwrap_or_else(|| panic!("run 行缺失"));
        assert_eq!(row.state, RunState::Completed, "自宿主本地执行完成");
        assert_eq!(row.attempt, 1, "本地单腿 attempt=1");
        rig.fx.cleanup().await;
    }
    // 形态 B：无登记（Unregistered）→ 本地接管（建新分支语义）。
    {
        let other = Uuid::now_v7().to_string();
        let rig = rig(
            WorkspaceAffinity::Unregistered,
            &other,
            Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        )
        .await;
        let _run_id = enqueue_run(&rig, "biz-p2b-unreg").await;
        let (record, epoch) = claim(&rig, "worker-b").await;
        let out = execute(&rig, &record.run_id)
            .await
            .unwrap_or_else(|e| panic!("unregistered execute: {e}"));
        let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
        assert_eq!(native_directive_kind(&out), None, "无登记不回队：{out}");
        let row = rig
            .slice_runs
            .get(&record.run_id)
            .await
            .unwrap_or_else(|e| panic!("get: {e}"))
            .unwrap_or_else(|| panic!("run 行缺失"));
        assert_eq!(row.state, RunState::Completed, "无登记本地接管完成");
        rig.fx.cleanup().await;
    }
    // 形态 C：登记宿主从未在 nodes 表注册（僵尸身份；护栏硬线=gone 判定失败
    // 即本地接管——两节点同遇僵尸宿主都本地执行，绝不互相回队成乒乓）。
    {
        let ghost = Uuid::now_v7().to_string();
        let other = Uuid::now_v7().to_string();
        let rig = rig(
            WorkspaceAffinity::Host(ghost.clone()),
            &other,
            Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        )
        .await;
        // 刻意不 seed ghost 的 nodes 行。
        let _run_id = enqueue_run(&rig, "biz-p2b-ghost").await;
        let (record, epoch) = claim(&rig, "worker-c").await;
        let out = execute(&rig, &record.run_id)
            .await
            .unwrap_or_else(|e| panic!("ghost-host execute: {e}"));
        let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
        assert_eq!(
            native_directive_kind(&out),
            None,
            "宿主行缺失（判定失败）绝不回队：{out}"
        );
        let row = rig
            .slice_runs
            .get(&record.run_id)
            .await
            .unwrap_or_else(|e| panic!("get: {e}"))
            .unwrap_or_else(|| panic!("run 行缺失"));
        assert_eq!(row.state, RunState::Completed, "判定失败本地接管完成");
        rig.fx.cleanup().await;
    }
}

/// ③ B2 租约域联（run 链内联形态，共享同一 InMemoryLeaseStore）：node-a 预置
/// 短 TTL 项目租约时，node-b 的 run 在有界等待窗内接管（holder TTL 过期抢占，
/// 设计 §2.2④）；完成路径 guard Drop → refs 归零 release → 租约行释放。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_lease_takeover_within_wait_cap_and_release_on_finish() {
    let node_a = Uuid::now_v7().to_string();
    let node_b = Uuid::now_v7().to_string();
    let store: Arc<dyn LeaseStore> = Arc::new(adk_core::InMemoryLeaseStore::new());
    let rig = rig(
        WorkspaceAffinity::Unregistered,
        &node_b,
        Some(Arc::clone(&store)),
    )
    .await;
    let pid = db_entities::sessions::Entity::find_by_id(rig.session)
        .one(rig.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"))
        .unwrap_or_else(|| panic!("会话行缺失"))
        .project_id;
    let resource = format!("workspace-project:{pid}");
    // node-a 预置 80ms 租约：node-b 的等待上限=2×TTL（600s 配置面）≫ 80ms——
    // 窗内必过期可抢占（holder 死亡必在窗内可接管的设计口径的最小化演示）。
    let held = store
        .acquire(&resource, &node_a, Duration::from_millis(80))
        .await
        .unwrap_or_else(|e| panic!("预置租约: {e}"));
    assert!(held.is_some(), "node-a 必须取得租约");

    let _run_id = enqueue_run(&rig, "biz-p2b-lease").await;
    let (record, epoch) = claim(&rig, "worker-node-b").await;
    let started = std::time::Instant::now();
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("租约接管腿 execute: {e}"));
    assert_eq!(native_directive_kind(&out), None, "接管后正常完成：{out}");
    let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
    assert!(
        started.elapsed() >= Duration::from_millis(80),
        "node-b 必须等 node-a 租约过期后才取得（有界等待窗内接管）：{:?}",
        started.elapsed()
    );
    let row = rig
        .slice_runs
        .get(&record.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    assert_eq!(row.state, RunState::Completed);
    // run 结束 → guard Drop → release（fire-and-forget 任务）→ 租约行释放。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let cur = store
            .current(&resource)
            .await
            .unwrap_or_else(|e| panic!("current: {e}"));
        if cur.is_none() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run 结束后工作区租约必须释放（refs 归零 release）"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    rig.fx.cleanup().await;
}

/// F1 回归（评审中危必修）：回队路径必须保留已登记未消费的 board 通知——判定链
/// 前移后回队轮零 drain（pending_count 不变），宿主接管轮 drain 恰一次且载荷
/// 到达模型上下文。还原即红：判定链回到 content 构建之后时，回队 return 前已
/// drain（pending_count=0、通知恒失）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn affinity_requeue_preserves_drained_board_pending() {
    let node_a = Uuid::now_v7().to_string();
    let node_b = Uuid::now_v7().to_string();
    let (rig, board) = rig_with_board(
        WorkspaceAffinity::Host(node_a.clone()),
        &node_b,
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        true,
    )
    .await;
    let board = board.unwrap_or_else(|| panic!("board 夹具缺失"));
    seed_node(&rig.db, &node_a, 0).await;
    board
        .enqueue_pending(rig.session, 1, "BOARD-P2B-F1-MARKER")
        .await
        .unwrap_or_else(|e| panic!("enqueue pending: {e}"));
    assert_eq!(board.pending_count(rig.session).await, 1);

    // 非宿主 claim → 回队：board 通知必须原封不动（零 drain）。
    let _run_id = enqueue_run(&rig, "biz-p2b-board").await;
    let (record, epoch) = claim(&rig, "worker-node-b").await;
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("回队腿 execute: {e}"));
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("requeue"),
        "非宿主 claim 回队：{out}"
    );
    let _ = worker_finish(&rig, &record.run_id, epoch, &out).await;
    assert_eq!(
        board.pending_count(rig.session).await,
        1,
        "回队轮绝不得消费 board 通知（F1：drain 先于判定链=通知恒失）"
    );

    // DF-1：回队行 not_before=now+poll_interval——等过一拍窗再认领。
    let row = rig
        .slice_runs
        .get(&record.run_id)
        .await
        .unwrap_or_else(|e| panic!("get: {e}"))
        .unwrap_or_else(|| panic!("run 行缺失"));
    sleep_past_not_before(row.not_before).await;

    // 宿主失联 → 本节点接管完成：通知 drain 恰一次且载荷到达模型上下文。
    set_node_heartbeat_age(&rig.db, &node_a, 120).await;
    let (record2, epoch2) = claim(&rig, "worker-node-b-again").await;
    let out = execute(&rig, &record2.run_id)
        .await
        .unwrap_or_else(|e| panic!("接管腿 execute: {e}"));
    assert_eq!(native_directive_kind(&out), None, "接管完成无指令：{out}");
    let _ = worker_finish(&rig, &record2.run_id, epoch2, &out).await;
    assert_eq!(
        board.pending_count(rig.session).await,
        0,
        "接管轮 drain 恰一次"
    );
    let reqs = rig.llm.requests();
    assert_eq!(
        reqs.len(),
        1,
        "回队腿不得调模型（通知在接管轮注入）：{}",
        reqs.len()
    );
    let text: String = reqs[0]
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
        text.contains("BOARD-P2B-F1-MARKER"),
        "board 通知载荷必须到达模型上下文：{text}"
    );
    rig.fx.cleanup().await;
}
