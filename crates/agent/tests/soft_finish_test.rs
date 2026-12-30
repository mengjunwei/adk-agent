//! 软收尾 wrapper（best-practices §2.2，P1-1）单元面：软终局错误判定 + wrapper
//! 身份一致性（goal 无人值守链仍消费 SoftFinishAgent）。P4 起经 `AgentService::run`
//! 的端到端软收尾用例随 legacy attended 执行面退役（wrapper 在 goal 链的行为由
//! server-core goal 装配与框架消费面承接）。
//! 证据：llm_agent.rs:4471-4477（超限）、5324-5334（空轮）均不经 recover_model_error
//! → PlatformHooks 拦不住，wrapper 是唯一捕获点（两机制正交）。
use std::sync::Arc;
use std::time::Duration;

use adk_core::identity::{SessionId, UserId};
use adk_core::{
    AdkError, Agent, Content, ErrorCategory, ErrorComponent, Llm, LlmResponse, Part, RunConfig,
};
use adk_runner::Runner;
use adk_session::CreateRequest;
use adk_session::SessionService as _;
use adk_session::inmemory::InMemorySessionService;
use agent::{AgentDeps, SoftFinishAgent};
use futures::StreamExt;
use llm::test_support::MockLlm;
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;

struct FixedKeyProvider([u8; 32]);

impl util::crypto::KeyProvider for FixedKeyProvider {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok(self.0)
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
        ..Default::default()
    };
    let store1 = transcript::storage::ObjectStorage::new(&storage_cfg)
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let store2 = transcript::storage::ObjectStorage::new(&storage_cfg)
        .unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), store1));
    let sessions = Arc::new(session::DbSessionService::new(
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
            util::redact::Redactor::new(),
        )),
        approvals: None,
        lease_store: Some(Arc::new(adk_core::InMemoryLeaseStore::new())),
        approval_timeout: Duration::from_secs(30),
        window_slot: None,
        board: None,
        subagent: std::sync::Arc::new(agent::SubagentSlot::empty()),
        durable_runs: None,
        memory: None,
        audit: None,
        workspace: None,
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
    let sealed = util::crypto::envelope::seal(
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
        vision: true,
        pre_model_guard: None,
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
        retry_reflect: None,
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

// ---- 超限软收尾端到端（小票修复回归：装配默认 max_iterations 8→500 后，
// 超过 500 步的 run 仍走软收尾而非裸错误——goal 链 server-core TeamRunnerProvider
// 同款包装形态：SoftFinishAgent::wrap(build_agent(DEFAULT_MAX_ITERATIONS))）。

/// 步进回显工具（超限脚本消耗用）：零副作用回显。
struct StepEchoTool;

impl std::fmt::Debug for StepEchoTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepEchoTool").finish()
    }
}

#[async_trait::async_trait]
impl adk_core::Tool for StepEchoTool {
    fn name(&self) -> &str {
        "step_echo"
    }
    fn description(&self) -> &str {
        "步进回显测试工具"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        Ok(serde_json::json!({ "echo": args }))
    }
}

/// 一轮「发起工具调用」的模型响应（异参防 LoopGuard「4 连同」误伤）。
fn step_call_script(step: u32) -> Vec<LlmResponse> {
    vec![LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "step_echo".into(),
            args: serde_json::json!({ "step": step }),
            id: Some(format!("call-sf-{step}")),
            thought_signature: None,
        }],
    })]
}

#[tokio::test(flavor = "multi_thread")]
async fn over_limit_run_soft_finishes_at_default_cap() {
    // 脚本：内层消耗满 500 轮（装配默认硬顶，第 501 轮检查点 yield
    //「Max iterations (500) exceeded」不耗模型调用）+ 收尾轮 1 轮文本
    const CAP: u32 = agent::DEFAULT_MAX_ITERATIONS;
    let mut script: Vec<Vec<LlmResponse>> = (0..CAP).map(step_call_script).collect();
    script.push(vec![LlmResponse::new(
        Content::new("model").with_text("SOFT-FINISH-SUMMARY 已完成 500 步"),
    )]);
    let mock = Arc::new(MockLlm::new("sf-e2e", script));
    let llm: Arc<dyn Llm> = mock.clone();

    let mut registry = tools::ToolRegistry::new().with_name("sf-e2e-tools");
    registry.register(Arc::new(StepEchoTool));
    let ctx = agent::AgentBuildContext {
        app_name: "sf-app".into(),
        agent_name: "root".into(),
        instruction: "测试 agent".into(),
        model: llm.clone(),
        tools: Arc::new(registry),
        max_iterations: CAP, // 装配默认 500（单源常量，与生产消费点同源）
        tool_timeout: Duration::from_secs(60),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        thinking_effort: None,
        retry_reflect: None,
        vision: true,
        pre_model_guard: None,
    };
    let inner = agent::build_agent(ctx)
        .await
        .unwrap_or_else(|e| panic!("build_agent 失败：{e}"));
    // goal 链同款包装（server-core lib.rs TeamRunnerProvider 形态）
    let wrapped = SoftFinishAgent::wrap(Arc::new(inner), llm.clone())
        .unwrap_or_else(|e| panic!("wrap 失败：{e}"));

    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "sf-app".into(),
            user_id: "tenant:u1".into(),
            session_id: Some("sf-session".into()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("建会话: {e}"));
    let runner = Runner::builder()
        .app_name("sf-app")
        .agent(wrapped)
        .session_service(sessions.clone() as Arc<dyn adk_session::SessionService>)
        .run_config(RunConfig::default())
        .build()
        .unwrap_or_else(|e| panic!("Runner 构造: {} {}", e.code, e.message));

    let uid = UserId::try_from("tenant:u1").unwrap_or_else(|e| panic!("UserId: {e}"));
    let sid = SessionId::try_from("sf-session").unwrap_or_else(|e| panic!("SessionId: {e}"));
    let mut stream = runner
        .run(
            uid,
            sid,
            Content::new("user").with_text("跑满 500 步后超限"),
        )
        .await
        .unwrap_or_else(|e| panic!("run 发起: {e}"));

    let mut text = String::new();
    let mut soft_errors: Vec<String> = Vec::new();
    // 整流消费加护栏超时（500 轮全离线脚本，秒级完成；挂死即断言失败）
    let drained = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(event) => {
                    if let Some(content) = &event.llm_response.content {
                        for part in &content.parts {
                            if let Part::Text { text: t } = part {
                                text.push_str(t);
                            }
                        }
                    }
                }
                Err(e) => soft_errors.push(format!("{} ({})", e.code, e.message)),
            }
        }
    })
    .await;
    assert!(
        drained.is_ok(),
        "事件流 120s 内必须自然耗尽（500 轮离线脚本不该挂死）"
    );

    // 超限错误必须被软收尾吞掉，收尾轮文本透出
    assert!(
        soft_errors.iter().all(|m| !m.contains("Max iterations")),
        "超限错误必须由 SoftFinishAgent 吞掉转收尾轮，实际外漏：{soft_errors:?}"
    );
    assert!(
        soft_errors.is_empty(),
        "整条事件流应无错误（软收尾成功路径），实际：{soft_errors:?}"
    );
    assert!(
        text.contains("SOFT-FINISH-SUMMARY"),
        "收尾轮文本必须透出（超 500 步仍软收尾不炸），实际文本：{text:?}"
    );
    // 模型调用次数 = 内层 500（满配额）+ 收尾 1（第 501 轮检查点在模型调用前
    // yield Err，不耗调用）——证明内层真跑满默认硬顶后才软收尾
    assert_eq!(
        mock.recorded().len(),
        usize::try_from(CAP).unwrap_or(0) + 1,
        "内层必须恰消耗满默认硬顶轮数，收尾轮恰好 1 次模型调用"
    );
}
