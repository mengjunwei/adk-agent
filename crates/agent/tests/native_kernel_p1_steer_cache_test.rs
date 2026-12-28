//! P1 M-3（缓存 provider 指纹、工具指纹、LRU 上限、密钥不明文进 key）与 M-4（steer stale 回收、
//! marker 去重、存活 attempt 不误收、Returned 自动转下一条消息入队）与附件/恢复判据 parity 测试。
//! 全离线假模型。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{Content, Event, Llm, OnConflict, Part, RunFilter, RunState, SteeringMarker};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_session::SessionService as _;
use agent::native_kernel::{
    NativeKernelConfig, NativeModelProvider, NativeModelSpec, SliceRunStore,
    provider_config_digest, user_turn_persisted_for_invocation,
};
use uuid::Uuid;

use harness::*;

#[test]
fn m3_provider_digest_hex_no_plaintext_and_turn_persisted_invocation_rule() {
    let base = llm::ResolvedModel {
        model_id: Uuid::now_v7(),
        model_key: "m1".into(),
        protocol: llm::ProviderProtocol::OpenAiCompatible,
        base_url: "https://api.example.test/v1".into(),
        api_key: "sk-super-secret-plaintext-key-xyz".into(),
        context_window: 128_000,
        thinking: llm::ThinkingCapability::Enabled,
        vision: llm::VisionCapability::Disabled,
        max_output: 4096,
    };
    let d1 = provider_config_digest(&base);
    assert!(
        d1.chars().all(|c| c.is_ascii_hexdigit()),
        "digest 是纯 hex 串：{d1}"
    );
    assert!(!d1.contains("sk-super-secret"));
    let mut base2 = base.clone();
    base2.api_key = "sk-another-key".into();
    assert_ne!(d1, provider_config_digest(&base2), "换 api_key digest 必变");
    let mut base3 = base.clone();
    base3.base_url = "https://other.example.test/v1".into();
    assert_ne!(
        d1,
        provider_config_digest(&base3),
        "换 base_url digest 必变"
    );
    // 期A：vision 位进摘要——建档补标 vision 必换缓存 key（防线/工具门随位变化）
    let mut base4 = base.clone();
    base4.vision = llm::VisionCapability::Enabled;
    assert_ne!(
        d1,
        provider_config_digest(&base4),
        "换 vision 位 digest 必变"
    );

    // user_turn_persisted 新判据：不依赖跨节点时钟，不被其他 steer user 行掩盖。
    let inv = "inv-original-1";
    let mut user_ev = Event::new(inv);
    user_ev.invocation_id = inv.into();
    user_ev.author = "user".into();
    user_ev.llm_response.content = Some(Content::new("user").with_text("首条用户消息"));
    user_ev.timestamp = chrono::Utc::now() - chrono::Duration::minutes(30); // 时钟严重偏慢也不影响

    let mut steer_ev = Event::new("inv-steer-9");
    steer_ev.invocation_id = "inv-steer-9".into();
    steer_ev.author = "user".into();
    steer_ev.actions.steering = Some(SteeringMarker {
        steer_id: "s-1".into(),
        sequence: 1,
        sender: "u".into(),
    });
    steer_ev.llm_response.content = Some(Content::new("user").with_text("后来落库的 steer 文本"));

    assert!(
        !user_turn_persisted_for_invocation(&[steer_ev.clone()], Some(inv)),
        "steer user 行绝不误判首条已落"
    );
    assert!(
        user_turn_persisted_for_invocation(&[steer_ev, user_ev.clone()], Some(inv)),
        "即使时钟偏 30 分钟，按 invocation 命中即已落"
    );
    assert!(
        !user_turn_persisted_for_invocation(&[user_ev], None),
        "无 invocation 引用时不盲目判真"
    );
}

// ---------------------------------------------------------------------------
// M-3：provider_digest 变化不命中旧 Agent + LRU 上限生效 + clear_agent_cache
// ---------------------------------------------------------------------------

struct SwitchProvider {
    cur: Mutex<(String, Arc<dyn Llm>)>,
}

impl std::fmt::Debug for SwitchProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitchProvider").finish()
    }
}

impl SwitchProvider {
    fn set(&self, digest: &str, m: Arc<dyn Llm>) {
        let mut g = self.cur.lock().unwrap_or_else(|e| e.into_inner());
        *g = (digest.to_string(), m);
    }
}

#[async_trait::async_trait]
impl NativeModelProvider for SwitchProvider {
    async fn resolve_model(
        &self,
        _t: Uuid,
        _s: Uuid,
        _o: Option<Uuid>,
    ) -> util::AppResult<NativeModelSpec> {
        let (d, m) = self.cur.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(NativeModelSpec {
            model: m,
            model_id: Uuid::nil(),
            context_window: 128_000,
            thinking_effort: None,
            pre_model_guard: None,
            vision: false,
            provider_digest: d,
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m3_provider_change_invalidates_cached_agent_and_lru_cap_holds() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    let llm_a = Arc::new(ScriptedLlm::new(
        "prov-A-model",
        vec![ScriptedResponse::text("answer-A")],
    ));
    let llm_b = Arc::new(ScriptedLlm::new(
        "prov-B-model",
        vec![ScriptedResponse::text("answer-B")],
    ));
    let provider = Arc::new(SwitchProvider {
        cur: Mutex::new(("digest-key-1".into(), llm_a.clone() as Arc<dyn Llm>)),
    });
    let cfg = NativeKernelConfig {
        agent_cache_max_entries: 1, // 上限 1：新指纹进缓存必触发 LRU 淘汰旧条目
        ..simple_cfg()
    };
    let stores = fx.stores().await;
    let slice = Arc::new(SliceRunStore::new(stores.inner_runs.clone()));
    let executor = Arc::new(agent::native_kernel::NativeExecutor::new(
        cfg.clone(),
        fx.make_deps(),
        provider.clone(),
        stores.clone(),
        slice,
        fx.bus_for_node(),
    ));
    let worker = agent::native_kernel::NativeWorker::spawn(&executor);
    let control = fx.node_control(&cfg, fx.stores().await);

    let r1 = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("c-run-a", "first"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("s1: {e}"));
    wait_until("run A Completed", Duration::from_secs(10), || {
        let runs = stores.inner_runs.clone();
        let id = r1.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;
    assert_eq!(llm_a.requests().len(), 1);
    assert_eq!(executor.agent_cache_len(), 1);

    // 切换 provider（digest 与底层 Llm 同时变——模拟换 api_key/base_url 后解析出新配置）：
    provider.set("digest-key-2", llm_b.clone() as Arc<dyn Llm>);
    let r2 = control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("c-run-b", "second"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("s2: {e}"));
    wait_until("run B Completed", Duration::from_secs(10), || {
        let runs = stores.inner_runs.clone();
        let id = r2.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;
    assert_eq!(
        llm_a.requests().len(),
        1,
        "provider 切换后第二次 run 绝不调用旧缓存里的 Llm"
    );
    assert_eq!(
        llm_b.requests().len(),
        1,
        "第二次 run 使用新 provider 配置构造的模型"
    );
    assert_eq!(
        executor.agent_cache_len(),
        1,
        "LRU 容量上限 1 生效，不随指纹增加无限膨胀"
    );

    executor.clear_agent_cache();
    assert_eq!(executor.agent_cache_len(), 0, "失效通知清缓存接口生效");
    worker.shutdown(Duration::from_secs(5)).await;
    fx.cleanup().await;
}

// ---------------------------------------------------------------------------
// M-4：steer stale 回收 / session marker 去重 / 存活 owner 不误收 / Returned 转下一条消息
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)] // SQL 列一一对应测试写入助手
async fn insert_steer_sql(
    stores: &agent::native_kernel::NativeStores,
    steer_id: &str,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    text: &str,
    status: &str,
    dispatched_at_us: Option<i64>,
    dispatched_run_id: Option<&str>,
    marker: Option<&str>,
) {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    sqlx::query(
        "INSERT INTO adk_native_steer_inbox \
         (steer_id, app_name, user_id, session_id, text, status, created_at_us, dispatched_at_us, dispatched_run_id, marker_steer_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(steer_id)
    .bind(tenant.to_string())
    .bind(owner.to_string())
    .bind(session.to_string())
    .bind(text)
    .bind(status)
    .bind(chrono::Utc::now().timestamp_micros() - 120_000_000i64)
    .bind(dispatched_at_us)
    .bind(dispatched_run_id)
    .bind(marker)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("insert steer row: {e}"));
}

async fn steer_status(stores: &agent::native_kernel::NativeStores, steer_id: &str) -> String {
    let pool = stores
        .steer
        .sqlite_pool()
        .unwrap_or_else(|| panic!("sqlite"));
    sqlx::query_scalar::<_, String>("SELECT status FROM adk_native_steer_inbox WHERE steer_id = $1")
        .bind(steer_id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("status query: {e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m4_steer_stale_reclaim_marker_dedupe_and_live_owner_guard() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let toolset = build_registry(vec![Arc::new(SlowEchoTool {
        delay: Duration::from_millis(700),
        started: started.clone(),
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    })]);
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // 会话里已有 marker `m-already` 的 steering 事件（代表该 steer 之前已持久化落库）。
    let mut sev = Event::new("inv-pre-steer");
    sev.author = "user".into();
    sev.actions.steering = Some(SteeringMarker {
        steer_id: "m-already".into(),
        sequence: 1,
        sender: owner.to_string(),
    });
    sev.llm_response.content =
        Some(Content::new("user").with_text("OLD-MARKER-TEXT-SHOULD-NOT-REINJECT"));
    fx.sessions
        .append_event(&session.to_string(), sev)
        .await
        .unwrap_or_else(|e| panic!("append steer ev: {e}"));

    let llm = Arc::new(ScriptedLlm::new(
        "m4-reclaim-model",
        vec![
            ScriptedResponse::function_call("slow_echo", serde_json::json!({"x": 1})),
            ScriptedResponse::text("reclaim-finished"),
        ],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = NativeKernelConfig {
        steer_reclaim_after: Duration::from_secs(30),
        ..simple_cfg()
    };
    let stores_a = fx.stores().await;
    let old_us = chrono::Utc::now().timestamp_micros() - 60_000_000i64;

    // S1：超期 dispatched 但 marker 已在会话 → 回收时识别已投递，标 delivered 不重投。
    insert_steer_sql(
        &stores_a,
        "s-marker-dup",
        tenant,
        owner,
        session,
        "OLD-MARKER-TEXT-SHOULD-NOT-REINJECT",
        "dispatched",
        Some(old_us),
        None,
        Some("m-already"),
    )
    .await;
    // S2：超期 dispatched 无 marker（原节点崩于 inbox 内未持久化）→ 回收重投给当前活跃 run。
    insert_steer_sql(
        &stores_a,
        "s-stale-fresh",
        tenant,
        owner,
        session,
        "RECLAIMED-STEER-TEXT-42",
        "dispatched",
        Some(old_us),
        None,
        None,
    )
    .await;

    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control_b = fx.node_control(&cfg, fx.stores().await);
    let sub = control_b
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("m4-reclaim-biz", "start slow tool"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));

    wait_until("慢工具执行中", Duration::from_secs(10), || {
        let s = started.clone();
        async move { s.load(std::sync::atomic::Ordering::SeqCst) }
    })
    .await;
    // S3：模拟「看似超期但归属 run 仍在 Running」的行 → 回收器检查归属 run 仍 Running 必须跳过。
    insert_steer_sql(
        &stores_a,
        "s-live-owner",
        tenant,
        owner,
        session,
        "MUST-NOT-PULL-FROM-LIVE-OWNER",
        "dispatched",
        Some(old_us),
        Some(&sub.durable_run_id),
        None,
    )
    .await;

    wait_until("S2 回收后已 delivered", Duration::from_secs(10), || {
        let st = stores_a.clone();
        async move { steer_status(&st, "s-stale-fresh").await == "delivered" }
    })
    .await;
    wait_until("run 完成", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let id = sub.durable_run_id.clone();
        async move { matches!(runs.get(&id).await, Ok(Some(r)) if r.state == RunState::Completed) }
    })
    .await;

    assert_eq!(steer_status(&stores_a, "s-marker-dup").await, "delivered");
    assert_eq!(
        steer_status(&stores_a, "s-live-owner").await,
        "dispatched",
        "原 attempt 仍 Running 的超期时间戳不误收其内存队列中的 steer"
    );

    let reqs = llm.requests();
    assert!(reqs.len() >= 2, "至少两次模型调用");
    let second_req_text: String = reqs[1]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        second_req_text.contains("RECLAIMED-STEER-TEXT-42"),
        "回收重投的 steer 进入下一模型请求：{second_req_text}"
    );
    // 注：原始 marker 消息本来就在会话历史里会出现在完整 prompt 中——判重应查会话里没有新增第二条同内容行/同 marker 事件。
    let identity = agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("id: {e}"));
    let sess_now = fx
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("sess: {e}"));
    let old_text_rows = sess_now.events().all().iter().filter(|ev| ev.author == "user" && ev.llm_response.content.as_ref().map(|c| c.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("OLD-MARKER-TEXT-SHOULD-NOT-REINJECT")))).unwrap_or(false)).count();
    assert_eq!(
        old_text_rows, 1,
        "已在会话持久化的 marker 不重复落第二条 user 消息"
    );
    let marker_cnt = sess_now
        .events()
        .all()
        .iter()
        .filter(|ev| {
            ev.actions
                .steering
                .as_ref()
                .is_some_and(|m| m.steer_id == "m-already")
        })
        .count();
    assert_eq!(marker_cnt, 1, "SteeringMarker=m-already 事件仍恰 1 条");
    assert!(
        !second_req_text.contains("MUST-NOT-PULL-FROM-LIVE-OWNER"),
        "存活 owner 的 steer 不被抢投"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m4_steer_returned_automatically_enqueued_as_next_normal_user_message() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;

    // 首轮纯文本流（无工具步 → 无安全点），chunk 间隔 150ms 留足窗口投 steer；
    // 第二轮给 Returned 自动转入的 follow-up run 输出最终答复。
    let mock = Arc::new(
        llm::test_support::MockLlm::new(
            "m4-returned",
            vec![
                vec![partial_text("p1 "), partial_text("p2 "), final_text("p3")],
                vec![final_text("followup-answer-ok")],
            ],
        )
        .with_chunk_delay(Duration::from_millis(150)),
    );
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(mock.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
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
            &run_input("m4-ret-orig", "原始问题"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    // 等第一帧增量到达（确认 run 在流中活跃）后立刻从 B 发 steer。
    let mut saw_delta = false;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(3), bus_b.recv()).await {
            Ok(Some(wire::SseEvent::TextDelta { .. })) => {
                saw_delta = true;
                break;
            }
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    assert!(saw_delta, "应在流活跃窗口收到增量帧");
    let payload = "RETURNED-STEER-AS-NEXT-MSG-88";
    let steer_id = control_b
        .steer(tenant, owner, session, payload.to_string(), Vec::new())
        .await
        .unwrap_or_else(|e| panic!("steer: {e}"));

    wait_until(
        "首轮与 Returned follow-up 两个 run 均 Completed",
        Duration::from_secs(20),
        || {
            let runs = stores_a.inner_runs.clone();
            let q = cfg.queue.clone();
            let s = session;
            async move {
                match runs
                    .list(
                        RunFilter::default()
                            .queue(q)
                            .session_id(s.to_string())
                            .states([RunState::Completed]),
                    )
                    .await
                {
                    Ok(v) => v.len() >= 2,
                    Err(_) => false,
                }
            }
        },
    )
    .await;

    let completed = stores_a
        .inner_runs
        .list(
            RunFilter::default()
                .queue(cfg.queue.clone())
                .session_id(session.to_string())
                .states([RunState::Completed]),
        )
        .await
        .unwrap_or_else(|e| panic!("list: {e}"));
    assert_eq!(
        completed.len(),
        2,
        "恰 2 个 Completed run（原始 + 幂等 follow-up，不重复开 run）：{completed:?}"
    );

    let reqs = mock.recorded();
    assert_eq!(reqs.len(), 2, "两个 run 各调用一次模型");
    let second_req_text: String = reqs[1]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        second_req_text.contains(payload),
        "Returned steer 文本作为下一 run 正常 user 消息送达模型：{second_req_text}"
    );
    assert_eq!(
        steer_status(&stores_a, &steer_id).await,
        "followup_enqueued"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parity_attachments_normalized_in_native_turn_and_json_roundtrip() {
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let llm = Arc::new(ScriptedLlm::new(
        "att-llm",
        vec![ScriptedResponse::text("att-ok")],
    ));
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(llm.clone() as Arc<dyn Llm>));
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control = fx.node_control(&cfg, fx.stores().await);

    let mut input = run_input("att-biz", "看附件");
    input.attachments.push(attachments::AttachmentInput {
        id: Uuid::now_v7(),
        filename: "note.txt".into(),
        mime_type: "text/plain".into(),
        bytes: b"ATTACH-BODY-MARKER-2026".to_vec(),
    });
    control
        .submit(tenant, team, owner, session, &input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    wait_until("附件 run Completed", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        async move {
            matches!(runs.list(RunFilter::default().session_id(session.to_string()).states([RunState::Completed])).await, Ok(v) if v.len() == 1)
        }
    })
    .await;
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1);
    let all_text: String = reqs[0]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        all_text.contains("ATTACH-BODY-MARKER-2026"),
        "附件归一化文本进入模型上下文：{all_text}"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
