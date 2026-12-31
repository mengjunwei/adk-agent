//! P2-C 检查点 epoch 围栏写入口 + 接管物化前置（集群批次 2 设计 §2.3/§2.4）
//! executor 层验收：
//! ① 终态序（冲突矩阵集成点 3）：checkpoint 上传在 finish 七步**之后**、终态
//!    事件写入**之前**——成功路径上传失败按 retryable 重排（上传重试由下一
//!    attempt 承担，指针未写=安全方向 D-1 时序③）；
//! ② 取消路径上传失败降级 warn 不阻断——绝不重排已取消的 run（RunInterrupted
//!    终态照常收敛）；
//! ③ 上传收到的围栏锚=工作区租约世代（`upload_checkpoint` 契约入参）——zombie
//!    最后一闸 lost() 与指针 CAS 拒绝由 glue/lease 测试面承载（本文件锚定
//!    executor 接线：上传只在租约在握时发起）。
//!
//! 全离线：ScriptedLlm 假模型 + 临时 SQLite stores + InMemoryLeaseStore +
//! 可编程 fake `RunWorkspace`（upload 结果脚本 + 调用序记录）；executor 手动
//! claim/execute（不起 worker 循环）。P2-C 的指针 CAS/物化链行为在
//! server-core workspace_glue 测试面（`workspace_glue_test.rs` P2-C 段）。
#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use adk_core::{DurableRunStore, LeaseStore, NewRun};
use adk_server::background::{WorkflowExecutor, WorkflowState};
use agent::native_kernel::{NATIVE_TARGET, NativeExecutor, SliceRunStore, native_directive_kind};
use agent::{AgentDeps, RunWorkspace};
use harness::*;
use sea_orm::EntityTrait as _;
use tokio_util::sync::CancellationToken;
use util::AppResult;
use uuid::Uuid;

/// 可编程 fake `RunWorkspace`（P2-C）：upload 结果按脚本弹出、全部调用序记录
/// （acquire/finish/upload——终态序断言面）。
struct FakeCheckpointWorkspace {
    upload_script: Mutex<Vec<Result<(), String>>>,
    calls: Mutex<Vec<&'static str>>,
    uploads: Mutex<Vec<(String, String, u64)>>,
}

impl FakeCheckpointWorkspace {
    fn failing(message: &'static str) -> Self {
        Self {
            upload_script: Mutex::new(vec![Err(message.to_string())]),
            calls: Mutex::new(Vec::new()),
            uploads: Mutex::new(Vec::new()),
        }
    }

    fn succeeding() -> Self {
        Self {
            upload_script: Mutex::new(vec![Ok(())]),
            calls: Mutex::new(Vec::new()),
            uploads: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn uploads(&self) -> Vec<(String, String, u64)> {
        self.uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl RunWorkspace for FakeCheckpointWorkspace {
    async fn acquire(
        &self,
        _session_id: &str,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> AppResult<()> {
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
        session_id: &str,
        run_id: &str,
        lease_epoch: u64,
    ) -> AppResult<()> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("upload");
        self.uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((session_id.to_string(), run_id.to_string(), lease_epoch));
        self.upload_script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .unwrap_or(Ok(()))
            .map_err(util::AppError::Internal)
    }
}

struct Rig {
    executor: Arc<NativeExecutor>,
    slice_runs: Arc<SliceRunStore>,
    db: db_core::Database,
    queue: String,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    fx: ClusterFixture,
}

async fn rig(
    self_node: &str,
    workspace: Arc<FakeCheckpointWorkspace>,
    lease_store: Option<Arc<dyn LeaseStore>>,
) -> Rig {
    let fx = ClusterFixture::new(build_registry(vec![])).await;
    let (tenant, _team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let (llm, provider) = scripted_provider(vec![adk_model::ScriptedResponse::text("p2c-ok")]);
    let _ = &llm;
    let mut cfg = simple_cfg();
    cfg.node_identity = Some(self_node.to_string());
    cfg.poll_interval = Duration::from_millis(25);
    let stores = fx.stores().await;
    let slice_runs =
        Arc::new(SliceRunStore::new(stores.inner_runs.clone()).with_lease_ttl(cfg.lease_ttl));
    // 租约池在场（cluster 形态）——上传只在租约在握时发起（executor 接线契约）。
    let base = fx.make_deps_with_lease_store(lease_store.clone(), None);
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
        db: fx.db.clone(),
        queue: cfg.queue.clone(),
        tenant,
        owner,
        session,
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
            "messages": [{"role": "user", "text": "P2C"}],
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

async fn execute_with_token(
    rig: &Rig,
    run_id: &str,
    cancel: CancellationToken,
) -> Result<serde_json::Value, String> {
    let fut = rig.executor.execute_durable(
        NATIVE_TARGET,
        WorkflowState::new(),
        adk_server::background::WorkflowRunContext::detached(run_id.to_string(), cancel),
    );
    match tokio::time::timeout(Duration::from_secs(30), fut).await {
        Ok(r) => r,
        Err(_) => panic!("execute_durable 30s 未决（await 挂死）"),
    }
}

async fn execute(rig: &Rig, run_id: &str) -> Result<serde_json::Value, String> {
    execute_with_token(rig, run_id, CancellationToken::new()).await
}

/// ① 终态序 + 成功路径上传失败 retryable 重排：调用序恒 acquire→finish→upload
/// （finish 七步先于 checkpoint——集成点 3 终态序），失败指令=failed+retryable
/// （上传重试由下一 attempt 承担；指针未写=安全方向）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_upload_failure_on_success_path_requeues_retryable() {
    let node = Uuid::now_v7().to_string();
    let fake = Arc::new(FakeCheckpointWorkspace::failing("存储分区（脚本注入）"));
    let rig = rig(
        &node,
        Arc::clone(&fake),
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
    )
    .await;
    let run_id = enqueue_run(&rig, "biz-p2c-fail").await;
    let (record, _epoch) = claim(&rig, "worker-a").await;
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("execute: {e}"));
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("failed"),
        "上传失败必须按失败指令收口（成功路径）：{out}"
    );
    assert!(
        out.to_string().contains("\"retryable\":true"),
        "成功路径上传失败必须 retryable（重排重试上传）：{out}"
    );
    assert_eq!(
        fake.calls(),
        vec!["acquire", "finish", "upload"],
        "终态序恒 acquire→finish→upload（checkpoint 捕获回写后共享区，集成点 3）"
    );
    assert_eq!(
        fake.uploads().len(),
        1,
        "上传恰一次（失败不再重试本轮——重排后由下一 attempt 承担）"
    );
    let _ = &run_id;
    rig.fx.cleanup().await;
}

/// ② 取消路径上传失败降级 warn 不阻断：run 仍按 Cancelled + 唯一 RunInterrupted
/// 收口（绝不重排已取消的 run），调用序同样 finish→upload。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_upload_failure_on_cancelled_run_degrades_to_cancelled_terminal() {
    let node = Uuid::now_v7().to_string();
    let fake = Arc::new(FakeCheckpointWorkspace::failing("存储分区（脚本注入）"));
    let rig = rig(
        &node,
        Arc::clone(&fake),
        Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
    )
    .await;
    let _run_id = enqueue_run(&rig, "biz-p2c-cancel").await;
    let (record, _epoch) = claim(&rig, "worker-b").await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let out = execute_with_token(&rig, &record.run_id, cancel)
        .await
        .unwrap_or_else(|e| panic!("execute: {e}"));
    assert_eq!(
        native_directive_kind(&out).as_deref(),
        Some("cancelled"),
        "取消路径上传失败必须降级 warn（run 仍按 Cancelled 收口）：{out}"
    );
    assert_eq!(
        fake.calls(),
        vec!["acquire", "finish", "upload"],
        "取消路径同样完整收尾+检查点（停止语义=别再跑了不是丢文件，终态序不变）"
    );
    rig.fx.cleanup().await;
}

/// ③ 上传收到的围栏锚=工作区租约世代：租约在握时上传恰一次、epoch 为真实
/// 租约世代（>0）；成功路径 run 正常完成；guard Drop 释放租约行（refs 归零）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_upload_receives_workspace_lease_epoch_and_completes() {
    let node = Uuid::now_v7().to_string();
    let fake = Arc::new(FakeCheckpointWorkspace::succeeding());
    let store: Arc<dyn LeaseStore> = Arc::new(adk_core::InMemoryLeaseStore::new());
    let rig = rig(&node, Arc::clone(&fake), Some(Arc::clone(&store))).await;
    let pid = db_entities::sessions::Entity::find_by_id(rig.session)
        .one(rig.db.conn())
        .await
        .unwrap_or_else(|e| panic!("查会话: {e}"))
        .unwrap_or_else(|| panic!("会话行缺失"))
        .project_id;
    let resource = format!("workspace-project:{pid}");
    let _run_id = enqueue_run(&rig, "biz-p2c-ok").await;
    let (record, _epoch) = claim(&rig, "worker-c").await;
    let out = execute(&rig, &record.run_id)
        .await
        .unwrap_or_else(|e| panic!("execute: {e}"));
    assert_eq!(
        native_directive_kind(&out),
        None,
        "上传成功路径 run 正常完成：{out}"
    );
    let uploads = fake.uploads();
    assert_eq!(uploads.len(), 1, "上传恰一次");
    let (sid, run_label, epoch) = &uploads[0];
    assert_eq!(sid, &rig.session.to_string(), "会话键透传");
    assert_eq!(run_label, &record.run_id, "durable run id 透传");
    assert!(
        *epoch > 0,
        "围栏锚必须为真实工作区租约世代（LeaseStore epoch 契约：acquire 即 ≥1）：{epoch}"
    );
    assert_eq!(
        fake.calls(),
        vec!["acquire", "finish", "upload"],
        "终态序不变（成功路径）"
    );
    // run 结束 → guard Drop → release → 租约行释放（refs 归零，P2-B2 语义回归）。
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
            "run 结束后工作区租约必须释放"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    rig.fx.cleanup().await;
}
