//! P1 H-1（drain-pin、全路由同一谓词、双向跨队列原子互斥 TOCTOU）与免确认准入谓词测试。
//! 全离线假模型，零外部 LLM 调用。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{Llm, LlmRequest, LlmResponseStream, OnConflict, RunState};
use agent::AgentDeps;
use agent::native_kernel::{
    NativeAdmissionGate, NativeControlPlane, NativeKernelConfig, NativeLegacyCrossGuard,
    NativeModelProvider, SliceRunStore, native_policy_allows_no_confirm,
    session_admits_native_policy,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use util::{AppError, AppResult};

use harness::*;

fn build_owned_deps(
    fx: &ClusterFixture,
    leases: Arc<dyn agent::SessionLease>,
    cross: Option<Arc<dyn agent::deps::SessionStartCrossGuard>>,
) -> AgentDeps {
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: fx.dir.join("obj").display().to_string(),
        bucket: String::new(),
    };
    let st1 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("st1: {e}"));
    let st2 = storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("st2: {e}"));
    let source = llm::DbModelSource::new(fx.db.clone(), Arc::new(FixedKeyProvider([7u8; 32])));
    AgentDeps {
        db: fx.db.clone(),
        transcript: Arc::new(transcript::TranscriptStore::new(fx.db.clone(), st1)),
        sessions: Arc::new(session_store::DbSessionService::new(
            fx.db.clone(),
            transcript::TranscriptStore::new(fx.db.clone(), st2),
        )),
        resolver: Arc::new(llm::ModelResolver::new(Arc::new(source))),
        tools: fx.tools.clone(),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util_redact::Redactor::new(),
        )),
        approvals: None,
        leases,
        native_cross_guard: cross,
        approval_timeout: Duration::from_secs(30),
        lease_ttl: Duration::from_secs(600),
        window_slot: None,
        board: None,
        subagent: Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        attended_runs: None,
        audit: None,
    }
}

async fn set_session_policy(fx: &ClusterFixture, session: uuid::Uuid, settings: serde_json::Value) {
    let mut m: db_entities::sessions::ActiveModel =
        db_entities::sessions::Entity::find_by_id(session)
            .one(fx.db.conn())
            .await
            .unwrap_or_else(|e| panic!("find session: {e}"))
            .unwrap_or_else(|| panic!("session missing"))
            .into();
    m.settings = Set(Some(settings));
    m.update(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("update settings: {e}"));
}

async fn seed_legacy_default_model(
    db: &db_core::Database,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    team: uuid::Uuid,
) {
    let provider_id = uuid::Uuid::now_v7();
    let model_id = uuid::Uuid::now_v7();
    let sealed = util_crypto::envelope::seal(
        &[7u8; 32],
        b"sk-test",
        &llm::api_key_aad(tenant, provider_id),
    )
    .unwrap_or_else(|e| panic!("seal key: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider_id),
        tenant_id: Set(tenant),
        name: Set(format!("legacy-prov-{provider_id}")),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:1".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(1),
        owner_user_id: Set(owner),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed llm_providers: {e}"));
    db_entities::llm_models::ActiveModel {
        id: Set(model_id),
        tenant_id: Set(tenant),
        provider_id: Set(provider_id),
        model_key: Set("mock-model".into()),
        display_name: Set("Mock".into()),
        capabilities: Set(Some(serde_json::json!({
            "context_window": 128_000u64, "thinking": true, "vision": false, "max_output": 4096u64
        }))),
        default_chat_model_id: Set(Some(model_id)),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed llm_models: {e}"));
}

#[derive(Debug, Default, Clone)]
struct SharedVecSink {
    events: Arc<std::sync::Mutex<Vec<wire::SseEvent>>>,
}

#[async_trait::async_trait]
impl agent::EventSink for SharedVecSink {
    async fn send(&mut self, ev: wire::SseEvent) -> AppResult<()> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ev);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p1_admission_policy_rules_and_rollout_whitelist() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let stores = fx.stores().await;
    let cfg = NativeKernelConfig {
        enabled: true,
        rollout_percent: 100,
        ..simple_cfg()
    };
    let gate = Arc::new(NativeAdmissionGate::new(
        &cfg,
        fx.db.clone(),
        stores.inner_runs.clone(),
    ));

    assert!(
        !gate.use_native(session).await,
        "缺省 ask_when_needed 不进 native"
    );
    assert!(!native_policy_allows_no_confirm(None));

    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "auto_approve"}),
    )
    .await;
    assert!(
        gate.use_native(session).await,
        "auto_approve 无 Ask 规则准入"
    );
    assert!(session_admits_native_policy(&fx.db, session).await);

    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "always_confirm"}),
    )
    .await;
    assert!(!gate.use_native(session).await, "always_confirm 留 legacy");
    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "ask_when_needed"}),
    )
    .await;
    assert!(!gate.use_native(session).await, "ask_when_needed 留 legacy");
    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "auto_approve"}),
    )
    .await;

    let other_team = uuid::Uuid::now_v7();
    db_entities::shell_rules::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        tenant_id: Set(tenant),
        priority: Set(10),
        pattern: Set("rm".into()),
        action: Set(1_i16),
        team_id: Set(Some(other_team)),
        enabled: Set(true),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("insert other team rule: {e}"));
    assert!(
        gate.use_native(session).await,
        "他团队锚 Ask 规则不影响本团队"
    );

    let own_rule_id = uuid::Uuid::now_v7();
    db_entities::shell_rules::ActiveModel {
        id: Set(own_rule_id),
        tenant_id: Set(tenant),
        priority: Set(20),
        pattern: Set("git".into()),
        action: Set(1_i16),
        team_id: Set(Some(team)),
        enabled: Set(true),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("insert own team rule: {e}"));
    assert!(
        !gate.use_native(session).await,
        "本团队启用强制 Ask 规则 → 留 legacy"
    );
    assert!(!session_admits_native_policy(&fx.db, session).await);

    let mut m: db_entities::shell_rules::ActiveModel =
        db_entities::shell_rules::Entity::find_by_id(own_rule_id)
            .one(fx.db.conn())
            .await
            .unwrap_or_else(|e| panic!("q: {e}"))
            .unwrap_or_else(|| panic!("rule"))
            .into();
    m.enabled = Set(false);
    m.update(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("upd: {e}"));
    assert!(
        gate.use_native(session).await,
        "禁用团队 Ask 规则后恢复准入"
    );

    let global_rule_id = uuid::Uuid::now_v7();
    db_entities::shell_rules::ActiveModel {
        id: Set(global_rule_id),
        tenant_id: Set(tenant),
        priority: Set(30),
        pattern: Set("curl".into()),
        action: Set(1_i16),
        team_id: Set(None),
        enabled: Set(true),
    }
    .insert(fx.db.conn())
    .await
    .unwrap_or_else(|e| panic!("global ask: {e}"));
    assert!(
        !gate.use_native(session).await,
        "租户全域启用 Ask 规则同样拦"
    );
    db_entities::shell_rules::Entity::delete_by_id(global_rule_id)
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("del: {e}"));

    gate.set_rollout_percent(0);
    assert!(
        !gate.use_native(session).await,
        "rollout=0 无白名单不进 native"
    );
    gate.set_whitelist(vec![session]);
    assert!(
        gate.use_native(session).await,
        "白名单命中不受 rollout=0 限制"
    );
    gate.set_whitelist(Vec::new());
    gate.set_rollout_percent(100);
    assert!(gate.use_native(session).await);

    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_drain_pin_holds_session_on_native_until_drained_even_switch_off() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "auto_approve"}),
    )
    .await;

    #[derive(Debug)]
    struct SlowLlm;
    #[async_trait::async_trait]
    impl Llm for SlowLlm {
        fn name(&self) -> &str {
            "h1-slow"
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
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some((Ok(partial_text(&format!("c{i}"))), i + 1))
            })))
        }
    }
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(Arc::new(SlowLlm)));
    let cfg = NativeKernelConfig {
        enabled: true,
        rollout_percent: 100,
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let gate = Arc::new(NativeAdmissionGate::new(
        &cfg,
        fx.db.clone(),
        stores_a.inner_runs.clone(),
    ));
    assert!(gate.use_native(session).await);

    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control_a = fx.node_control(&cfg, stores_a.clone());
    let sub = control_a
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("h1-r1", "开始"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("native Running", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Running) }
    })
    .await;

    gate.set_rollout_percent(0);
    gate.set_enabled(false);
    assert!(
        gate.use_native(session).await,
        "回退开关全关时存量 native 非终态会话仍钉在 native"
    );

    let fired = control_a
        .cancel(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert!(fired, "回退开关切换不影响 cancel 打到在途 native run");
    wait_until("R1 Cancelled 排空", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Cancelled) }
    })
    .await;
    assert!(
        !gate.use_native(session).await,
        "排空后新会话才允许回 legacy"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// 跟踪执行活跃区间的 Llm（流结束前保持 active，Drop 兜底释放），可跨 legacy/native 共享同一重叠探针。
#[derive(Debug)]
struct OverlapProbeLlm {
    name: String,
    active: Arc<AtomicUsize>,
    other_active: Arc<AtomicUsize>,
    overlap_seen: Arc<AtomicBool>,
}

impl OverlapProbeLlm {
    fn new(
        name: &str,
        active: Arc<AtomicUsize>,
        other_active: Arc<AtomicUsize>,
        overlap_seen: Arc<AtomicBool>,
    ) -> Self {
        Self {
            name: name.into(),
            active,
            other_active,
            overlap_seen,
        }
    }
}

#[async_trait::async_trait]
impl Llm for OverlapProbeLlm {
    fn name(&self) -> &str {
        &self.name
    }
    async fn generate_content(
        &self,
        _r: LlmRequest,
        _s: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        if cur > 1 || self.other_active.load(Ordering::SeqCst) > 0 {
            self.overlap_seen.store(true, Ordering::SeqCst);
        }
        let mut s = Box::pin(futures::stream::iter(vec![
            Ok(partial_text("p")),
            Ok(final_text("done")),
        ]))
            as futures::stream::BoxStream<'static, adk_core::Result<adk_core::LlmResponse>>;
        let active = self.active.clone();
        let other = self.other_active.clone();
        let overlap = self.overlap_seen.clone();
        Ok(Box::pin(async_stream::stream! {
            struct Dec(Arc<AtomicUsize>);
            impl Drop for Dec {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _d = Dec(active);
            while let Some(item) = futures::StreamExt::next(&mut s).await {
                tokio::time::sleep(Duration::from_millis(25)).await;
                if other.load(Ordering::SeqCst) > 0 {
                    overlap.store(true, Ordering::SeqCst);
                }
                yield item;
            }
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_cross_queue_atomic_interlock_never_dual_running_executors() {
    static MOCK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _mock_guard = MOCK_LOCK.lock().await;

    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    seed_legacy_default_model(&fx.db, tenant, owner, team).await;
    let session = fx.session(tenant, owner).await;

    let lease_store: Arc<dyn adk_core::LeaseStore> = Arc::new(adk_core::InMemoryLeaseStore::new());
    let legacy_leases: Arc<dyn agent::SessionLease> =
        Arc::new(agent::StoreSessionLease::new(lease_store.clone()));
    let native_leases: Arc<dyn agent::SessionLease> =
        Arc::new(agent::StoreSessionLease::new(lease_store.clone()));

    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let cross: Arc<dyn agent::deps::SessionStartCrossGuard> = Arc::new(
        NativeLegacyCrossGuard::new(stores_a.inner_runs.clone(), cfg.queue.clone()),
    );
    let legacy_agent = Arc::new(agent::AgentService::new(build_owned_deps(
        &fx,
        legacy_leases.clone(),
        Some(cross),
    )));
    let native_control = Arc::new(NativeControlPlane::new(
        cfg.clone(),
        Arc::new(build_owned_deps(&fx, native_leases.clone(), None)),
        Arc::new(SliceRunStore::new(stores_a.inner_runs.clone())),
        stores_a.clone(),
        fx.bus_for_node(),
    ));

    let legacy_active = Arc::new(AtomicUsize::new(0));
    let native_active = Arc::new(AtomicUsize::new(0));
    let overlap_seen = Arc::new(AtomicBool::new(false));
    let legacy_llm = Arc::new(OverlapProbeLlm::new(
        "legacy-probe",
        legacy_active.clone(),
        native_active.clone(),
        overlap_seen.clone(),
    ));
    llm::test_support::install_default(legacy_llm);

    // ---- Case A 确定性：legacy 已持会话 guard 在跑 → native submit 在准入锁上被拒，native 零入队 ----
    let svc_a = legacy_agent.clone();
    let mut sink_a = SharedVecSink::default();
    let legacy_task = tokio::spawn(async move {
        svc_a
            .run(
                tenant,
                team,
                owner,
                session,
                run_input("caseA-leg", "hi"),
                &mut sink_a,
            )
            .await
    });
    wait_until("legacy guard 持有", Duration::from_secs(10), || {
        let l = legacy_leases.clone();
        async move { l.is_held(session).await }
    })
    .await;
    let rej = native_control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("caseA-nat", "x"),
            OnConflict::Reject,
        )
        .await;
    assert!(
        matches!(rej, Err(AppError::Conflict(_))),
        "legacy 持锁时 native submit 必 Conflict：{rej:?}"
    );
    legacy_task
        .await
        .unwrap_or_else(|e| panic!("legacy join: {e}"))
        .unwrap_or_else(|e| panic!("caseA legacy run: {e}"));

    // ---- Case B 确定性：native 行已落非终态 → legacy 在 cross guard 处被拒且零模型调用 ----
    let nat_b = native_control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("caseB-nat", "nat"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("caseB native submit: {e}"));
    let mut sink_b = SharedVecSink::default();
    let r_b = legacy_agent
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("caseB-leg", "leg"),
            &mut sink_b,
        )
        .await;
    assert!(
        matches!(r_b, Err(AppError::Conflict(_))),
        "native 未完结时 legacy run 必 Conflict：{r_b:?}"
    );
    assert!(
        !legacy_leases.is_held(session).await,
        "legacy 被拒后未泄漏 guard"
    );
    native_control
        .cancel(tenant, session)
        .await
        .unwrap_or_else(|e| panic!("cancel b: {e}"));
    wait_until("CaseB 排空", Duration::from_secs(5), || {
        let runs = stores_a.inner_runs.clone();
        let id = nat_b.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state.is_terminal()) }
    })
    .await;

    // ---- Case C 并发双向同时到达（barrier 同步起跑 12 轮，native worker 实时消费）：绝不双活跃执行 ----
    let native_llm = Arc::new(OverlapProbeLlm::new(
        "native-probe",
        native_active.clone(),
        legacy_active.clone(),
        overlap_seen.clone(),
    ));
    let native_models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(native_llm));
    let exec = Arc::new(agent::native_kernel::NativeExecutor::new(
        cfg.clone(),
        Arc::new(build_owned_deps(&fx, native_leases.clone(), None)),
        native_models,
        stores_a.clone(),
        Arc::new(SliceRunStore::new(stores_a.inner_runs.clone())),
        fx.bus_for_node(),
    ));
    let worker = agent::native_kernel::NativeWorker::spawn(&exec);

    let legacy_completed_runs = Arc::new(AtomicUsize::new(0));
    let native_submitted = Arc::new(AtomicUsize::new(0));
    // 前 4 轮 legacy 先起跑（native 睡 5ms）、再 4 轮 native 先起跑（legacy 睡 5ms），保证两个互斥方向
    // 都有确定性获胜样本；最后 10 轮纯 barrier 同时释放压真实竞态（不受单次调度偏斜影响稳定性）。
    for round in 0..18 {
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let b1 = barrier.clone();
        let svc = legacy_agent.clone();
        let lc = legacy_completed_runs.clone();
        let leg_delay = if (4..8).contains(&round) {
            Duration::from_millis(5)
        } else {
            Duration::ZERO
        };
        let l_task = tokio::spawn(async move {
            b1.wait().await;
            if !leg_delay.is_zero() {
                tokio::time::sleep(leg_delay).await;
            }
            let mut sink = SharedVecSink::default();
            if svc
                .run(
                    tenant,
                    team,
                    owner,
                    session,
                    run_input(&format!("race-leg-{round}"), "leg"),
                    &mut sink,
                )
                .await
                .is_ok()
            {
                lc.fetch_add(1, Ordering::SeqCst);
            }
        });
        let nc = native_control.clone();
        let b2 = barrier.clone();
        let ns = native_submitted.clone();
        let nat_delay = if round < 4 {
            Duration::from_millis(5)
        } else {
            Duration::ZERO
        };
        let n_task = tokio::spawn(async move {
            b2.wait().await;
            if !nat_delay.is_zero() {
                tokio::time::sleep(nat_delay).await;
            }
            if nc
                .submit(
                    tenant,
                    team,
                    owner,
                    session,
                    &run_input(&format!("race-nat-{round}"), "nat"),
                    OnConflict::Reject,
                )
                .await
                .is_ok()
            {
                ns.fetch_add(1, Ordering::SeqCst);
            }
        });
        barrier.wait().await;
        l_task.await.unwrap_or_else(|e| panic!("join l: {e}"));
        n_task.await.unwrap_or_else(|e| panic!("join n: {e}"));
        wait_until("round 排空", Duration::from_secs(10), || {
            let l = legacy_leases.clone();
            let runs = stores_a.inner_runs.clone();
            let q = cfg.queue.clone();
            async move {
                if l.is_held(session).await {
                    return false;
                }
                matches!(
                    runs.list(
                        adk_core::RunFilter::default()
                            .queue(q)
                            .session_id(session.to_string())
                            .states([RunState::Queued, RunState::Running, RunState::Waiting])
                    )
                    .await,
                    Ok(v) if v.is_empty()
                )
            }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    assert!(
        !overlap_seen.load(Ordering::SeqCst),
        "跨队列双向并发提交 12 轮从未出现 legacy 与 native 同时活跃执行"
    );
    assert!(
        legacy_completed_runs.load(Ordering::SeqCst) > 0
            && native_submitted.load(Ordering::SeqCst) > 0,
        "两侧都有获胜样本（非一侧恒败假绿）：legacy={} native={}",
        legacy_completed_runs.load(Ordering::SeqCst),
        native_submitted.load(Ordering::SeqCst)
    );

    llm::test_support::reset_default();
    worker.shutdown(Duration::from_secs(5)).await;
    fx.cleanup().await;
}
