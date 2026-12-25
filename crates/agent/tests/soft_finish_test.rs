//! 软收尾 wrapper（best-practices §2.2，P1-1）：捕获两类终局错误（Max iterations /
//! model.empty_response）后追加一次禁工具纯文本总结 run，硬 Err 变体面收尾。
//! 证据：llm_agent.rs:4471-4477（超限）、5324-5334（空轮）均不经 recover_model_error
//! → PlatformHooks 拦不住，wrapper 是唯一捕获点（两机制正交）。
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    AdkError, Agent, Content, ErrorCategory, ErrorComponent, Llm, LlmRequest, LlmResponse,
    LlmResponseStream,
};
use adk_session::SessionService as _;
use agent::{AgentDeps, AgentService, RunInput, SoftFinishAgent, StoreSessionLease};
use llm::test_support::{self, MockLlm};
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;
use wire::SseEvent;

/// 全局 mock 与其他 install_default 测试互斥（段内串行避免脚本互踩）。
static MOCK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct FixedKeyProvider([u8; 32]);

impl util_crypto::KeyProvider for FixedKeyProvider {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok(self.0)
    }
}

// ---- 夹具（形态同 run_flow_test） ----

#[derive(Default)]
struct SharedSink(std::sync::Mutex<Vec<SseEvent>>);

#[async_trait::async_trait]
impl agent::EventSink for SharedSink {
    async fn send(&mut self, sse: SseEvent) -> util::AppResult<()> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).push(sse);
        Ok(())
    }
}

impl SharedSink {
    fn snapshot(&self) -> Vec<SseEvent> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

async fn setup() -> AgentDeps {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("SQLite 夹具失败：{e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let root = std::env::temp_dir().join(format!("adk-sf-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    };
    let store1 =
        storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let store2 =
        storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), store1));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store2),
    ));
    let source = llm::DbModelSource::new(db.clone(), Arc::new(FixedKeyProvider([7u8; 32])));
    let resolver = Arc::new(llm::ModelResolver::new(Arc::new(source)));
    AgentDeps {
        db,
        transcript,
        sessions,
        resolver,
        tools: Arc::new(agent::StaticToolset::new(Arc::new(
            tools::ToolRegistry::new(),
        ))),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util_redact::Redactor::new(),
        )),
        approvals: None,
        leases: Arc::new(StoreSessionLease::new(Arc::new(
            adk_core::InMemoryLeaseStore::new(),
        ))),
        native_cross_guard: None,
        approval_timeout: Duration::from_secs(30),
        lease_ttl: Duration::from_secs(600), // 测试缺省档（= [ha] 缺省）
        window_slot: None,
        board: None,
        subagent: std::sync::Arc::new(agent::SubagentSlot::empty()),
        // 无人值守 run store（Task 5）：本测试为 attended 路径，恒 None
        durable_runs: None,
        // 记忆后端（[memory] 域）：本测试不装配，恒 None（零泄漏缺省）
        memory: None,
        // attended durable 镜像面（HA H2）：测试形态不装配，恒 None
        attended_runs: None,
        audit: None, // 治理审计挂点（对账裁定项二）——测试形态旁路
    }
}

async fn seed_and_session(
    deps: &AgentDeps,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    session: uuid::Uuid,
) -> uuid::Uuid {
    db_entities::tenants::ActiveModel {
        created_by: sea_orm::Set(None),
        id: Set(tenant),
        name: Set("测试租户".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),
    }
    .insert(deps.db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed tenants 失败：{e}"));
    db_entities::users::ActiveModel {
        id: Set(owner),
        username: Set(Some("tester".into())),
        password_hash: Set("test-only".into()),
        display_name: Set("测试用户".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(deps.db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed users 失败：{e}"));
    let team = db_entities::fixtures::seed_team(deps.db.conn(), tenant, owner).await;
    let provider_id = uuid::Uuid::now_v7();
    let model_id = uuid::Uuid::now_v7();
    let sealed = util_crypto::envelope::seal(
        &[7u8; 32],
        b"sk-test",
        &llm::api_key_aad(tenant, provider_id),
    )
    .unwrap_or_else(|e| panic!("api_key 信封加密失败：{e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider_id),
        tenant_id: Set(tenant),
        name: Set("mock-provider".into()),
        protocol: Set(1),
        base_url: Set("http://127.0.0.1:1".into()),
        api_key_enc: Set(Some(sealed)),
        key_suffix: Set(None),
        enabled: Set(true),
        team_id: Set(team),
        visibility: Set(1),
        owner_user_id: Set(owner),
    }
    .insert(deps.db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed providers 失败：{e}"));
    db_entities::llm_models::ActiveModel {
        id: Set(model_id),
        tenant_id: Set(tenant),
        provider_id: Set(provider_id),
        model_key: Set("mock-model".into()),
        display_name: Set("Mock 模型".into()),
        capabilities: Set(Some(serde_json::json!({
            "context_window": 128_000u64,
            "thinking": false,
            "vision": false,
            "max_output": 4096u64,
        }))),
        default_chat_model_id: Set(Some(model_id)),
    }
    .insert(deps.db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed models 失败：{e}"));
    deps.sessions
        .create(adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("session 创建失败：{e}"));
    team
}

fn run_input(run_id: &str) -> RunInput {
    RunInput {
        run_id: run_id.into(),
        trace_id: format!("trace-{run_id}"),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            text: "帮我处理一个任务".into(),
        }],
        attachments: vec![],
        model_override: None,
        thinking: false,
    }
}

// ---- 单元：两类软终局错误判定 ----

#[test]
fn soft_failure_detection_unit() {
    use agent::soft_finish::is_terminal_soft_failure;
    // 空轮：code 精确匹配
    let empty = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.empty_response",
        "空响应",
    );
    assert!(is_terminal_soft_failure(&empty), "空轮必须触发软收尾");
    // 超限：code 无区分度（agent.legacy），按 message 形态识别
    let limit = AdkError::agent("Max iterations (100) exceeded");
    assert!(is_terminal_soft_failure(&limit), "超限必须触发软收尾");
    // 其他错误不触发（走 PlatformHooks/上抛）
    let net = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Unavailable,
        "model.unavailable",
        "上游连接失败",
    );
    assert!(!is_terminal_soft_failure(&net), "非软终局错误透传");
    let limit_half = AdkError::agent("Max iterations will be raised soon");
    assert!(
        !is_terminal_soft_failure(&limit_half),
        "message 形态必须两端匹配（starts_with + ends_with）"
    );
}

// ---- wrapper 身份 ----

#[tokio::test]
async fn wrapper_identity_matches_inner() {
    let deps = setup().await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let _team = seed_and_session(&deps, tenant, owner, session).await;
    let resolved = deps
        .resolver
        .resolve(tenant, None, session)
        .await
        .unwrap_or_else(|e| panic!("模型解析失败：{e}"));
    let llm = llm::ProviderFactory::build(&resolved).unwrap_or_else(|e| panic!("构造失败：{e}"));
    let ctx = agent::AgentBuildContext {
        thinking_effort: None,
        app_name: tenant.to_string(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: llm.clone(),
        tools: Arc::new(tools::ToolRegistry::new()),
        max_iterations: 8,
        tool_timeout: Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
    };
    let inner = agent::build_agent(ctx)
        .await
        .unwrap_or_else(|e| panic!("build_agent 失败：{e}"));
    let inner_desc = inner.description().to_string();
    let wrapper =
        SoftFinishAgent::wrap(Arc::new(inner), llm).unwrap_or_else(|e| panic!("wrap 失败：{e}"));
    assert_eq!(
        wrapper.name(),
        "root",
        "与 inner 同名（starts_run/author 一致性）"
    );
    assert_eq!(
        wrapper.description(),
        inner_desc,
        "description 与 inner 一致"
    );
    assert!(
        wrapper.sub_agents().is_empty(),
        "官方 Wrapper 模式：sub_agents 为空"
    );
}

// ---- 端到端：空轮触发收尾 ----

#[tokio::test]
async fn empty_response_triggers_soft_finish() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let deps = setup().await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_and_session(&deps, tenant, owner, session).await;
    // 空轮帧：content=None + turn_complete=true → LlmAgent 判 empty_response Err；
    // 第二次调用（finisher）返回收尾文本。
    let empty_frame = LlmResponse {
        turn_complete: true,
        ..Default::default()
    };
    let mock = Arc::new(MockLlm::new(
        "mock-sf",
        vec![
            vec![empty_frame],
            vec![llm_final_text(
                "已处理到一半：任务目标已确认，建议稍后重试。",
            )],
        ],
    ));
    test_support::install_default(mock.clone());
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-sf1"),
        &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("空轮必须被软收尾兜住而非 Err：{e:?}"));
    test_support::reset_default();
    let recorded = mock.recorded();
    assert_eq!(
        recorded.len(),
        2,
        "inner 失败后必须发起 finisher 第二次模型调用，实际 {} 次",
        recorded.len()
    );
    let evs = sink.snapshot();
    let finished_text = evs.iter().any(|e| match e {
        SseEvent::TextDelta { delta } => delta.contains("已处理到一半"),
        _ => false,
    });
    assert!(finished_text, "收尾文本必须经 SSE 下发，实际 {evs:?}");
    let last_ok = matches!(&evs.last(), Some(SseEvent::RunFinished { .. }));
    assert!(last_ok, "run 以正常终态收尾，实际末帧 {evs:?}");
}

// ---- 端到端：收尾失败回退原始错误 ----

/// 两阶段自定义 Llm：第一次返回空轮流（触发软收尾），第二次（finisher）直接 Err。
struct TwoPhaseLlm {
    first_done: std::sync::Mutex<bool>,
}

#[async_trait::async_trait]
impl Llm for TwoPhaseLlm {
    fn name(&self) -> &str {
        "two-phase"
    }
    fn context_window(&self) -> Option<u64> {
        Some(128_000)
    }
    async fn generate_content(
        &self,
        _req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let mut first = self.first_done.lock().unwrap_or_else(|p| p.into_inner());
        if !*first {
            *first = true;
            let r = LlmResponse {
                turn_complete: true,
                ..Default::default()
            };
            return Ok(Box::pin(futures::stream::iter(vec![Ok(r)])));
        }
        Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Unavailable,
            "model.unavailable",
            "收尾轮上游也挂了",
        ))
    }
}

#[tokio::test]
async fn finisher_failure_falls_back_to_original_error() {
    let _mock_guard = MOCK_LOCK.lock().await;
    test_support::reset_default(); // 清掉可能残留的全局 mock，走 TwoPhaseLlm
    let deps = setup().await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_and_session(&deps, tenant, owner, session).await;
    test_support::install_default(Arc::new(TwoPhaseLlm {
        first_done: std::sync::Mutex::new(false),
    }));
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    let res = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-sf2"),
            &mut sink,
        )
        .await;
    test_support::reset_default();
    let err = match res {
        Err(e) => e,
        Ok(()) => panic!("收尾轮失败必须回退原始错误上抛"),
    };
    // 原始空轮错误优先于收尾轮的网络错误（fail-back 语义）。svc 出口为 AppError
    //（pump 唯一信封出口转 Upstream，message = 原始 code + message）。
    match &err {
        util::AppError::Upstream(msg) => assert!(
            msg.contains("model.empty_response"),
            "原始空轮错误优先（fail-back），实际 {msg}"
        ),
        other => panic!("应为 Upstream 变体，实际 {other:?}"),
    }
}

fn llm_final_text(text: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.turn_complete = true;
    r
}
