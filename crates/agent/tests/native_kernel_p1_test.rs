//! P4 准入谓词测试：drain-pin（native 非终态行钉住）、全路由同一谓词与全类型策略准入。
//! 全离线假模型，零外部 LLM 调用。（P4 退役说明：H-1 双向跨队列互斥已随 legacy 执行面
//! 退役——跨链 `session:{id}` 准入锁与反向栅栏删除，并发仲裁唯一事实源 =
//! `concurrency_key` + `OnConflict`；见 native_kernel_failover_test 的 t5a。）

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, LlmRequest, LlmResponseStream, OnConflict, RunState};
use agent::native_kernel::{
    NativeAdmissionGate, NativeKernelConfig, NativeModelProvider, native_policy_supports_approvals,
    session_admits_native_policy,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};

use harness::*;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_admission_admits_confirm_policies_and_ask_rules_rollout_gates() {
    // P2 语义：native 内核已支持人工确认挂起（park + 窄表卡片 + REST 回填 + wake），
    // 故三档审批策略与启用中的强制 Ask 规则都不再把会话挡在 legacy——P1「只放
    // auto_approve / 排除 Ask 规则」的收窄随 `confirmation_leak` 防呆一并退役。
    // P4 起默认即 enabled=true / rollout=100（全量放行）；本测试显式传参保持
    // 对「显式配置准入面」的覆盖（与默认值翻转正交）。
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

    // 缺省（无 settings）→ resolve 回默认 ask_when_needed → P2 支持审批挂起 → 准入。
    assert!(
        gate.use_native(session).await,
        "P2：缺省 ask_when_needed 也进 native（审批挂起已生产化）"
    );
    assert!(native_policy_supports_approvals(None));

    for policy in ["auto_approve", "ask_when_needed", "always_confirm"] {
        set_session_policy(
            &fx,
            session,
            serde_json::json!({ "approvalPolicy": policy }),
        )
        .await;
        assert!(
            gate.use_native(session).await,
            "P2：{policy} 策略必须准入 native"
        );
        assert!(session_admits_native_policy(&fx.db, session).await);
    }
    // 非法策略值回默认 ask_when_needed，同样支持。
    set_session_policy(
        &fx,
        session,
        serde_json::json!({ "approvalPolicy": "bogus" }),
    )
    .await;
    assert!(native_policy_supports_approvals(Some(
        &serde_json::json!({ "approvalPolicy": "bogus" })
    )));
    set_session_policy(
        &fx,
        session,
        serde_json::json!({"approvalPolicy": "ask_when_needed"}),
    )
    .await;

    // 强制 Ask 规则（团队锚 / 租户全域）不再排除 native——工具侧 Ask 挂起走原生 park。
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
        gate.use_native(session).await,
        "P2：本团队启用强制 Ask 规则照样进 native（挂起由原生承接）"
    );
    assert!(session_admits_native_policy(&fx.db, session).await);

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
        gate.use_native(session).await,
        "P2：租户全域 Ask 规则同样不拦 native"
    );
    db_entities::shell_rules::Entity::delete_by_id(global_rule_id)
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("del: {e}"));
    db_entities::shell_rules::Entity::delete_by_id(own_rule_id)
        .exec(fx.db.conn())
        .await
        .unwrap_or_else(|e| panic!("del2: {e}"));

    // 灰度面语义不变（默认开关/比例的对外行为零变化）。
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
        "drain-pin：存量 native 非终态会话仍钉在 native（开关面不影响在途 run 读链）"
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
        "排空后（无 native 非终态行）谓词不再钉住（P4：无 legacy 可回，谓词归 false 仅表达准入复核未命中）"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
