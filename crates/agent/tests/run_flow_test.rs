//! AgentService 全链路：MockLlm 回放 + transcript 落库 + SSE 序列（SQLite，不触网）。
//!
//! 覆盖：run 全链路（lifecycle/text_delta/tool_call/usage 落库）、无模型 4301 语义、
//! steer 注入（MockLlm recorded 里可见）、cancel 中断活跃 run、审批桥回路与 service.approve。
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    Content, LlmResponse, Part, ToolConfirmationHandler, ToolConfirmationRequest, UsageMetadata,
};
use adk_session::SessionService as _;
use agent::{AgentDeps, AgentService, EventSink, RunInput, StoreSessionLease};
use llm::{DbModelSource, ModelResolver};
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tools::ApprovalStore as _;
use transcript::{EventKind, EventRole};
use wire::SseEvent;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

struct FixedKeyProvider([u8; 32]);

impl util_crypto::KeyProvider for FixedKeyProvider {
    fn master_key(&self) -> util::AppResult<[u8; 32]> {
        Ok(self.0)
    }
}

/// 多线程共享的 SSE 收集器（run 在 spawn 里执行时轮询断言用）。
#[derive(Clone, Default)]
struct SharedSink(Arc<std::sync::Mutex<Vec<SseEvent>>>);

#[async_trait::async_trait]
impl EventSink for SharedSink {
    async fn send(&mut self, ev: SseEvent) -> util::AppResult<()> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).push(ev);
        Ok(())
    }
}

impl SharedSink {
    fn snapshot(&self) -> Vec<SseEvent> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// 测试工具：延迟后回显参数（给 steer/cancel 留活跃窗口）。
struct EchoTool {
    delay: Duration,
}

#[async_trait::async_trait]
impl adk_core::Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "回显输入参数（测试工具）"
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Ok(serde_json::json!({ "echo": args }))
    }
}

/// 审批存储内存实现（桥回路断言用）。
#[derive(Default)]
struct MockApprovalStore {
    pending: std::sync::Mutex<Vec<tools::ApprovalRequest>>,
    /// function_call_id → 已回填决定（take_decision 消费）
    decisions: std::sync::Mutex<HashMap<String, tools::ApprovalDecision>>,
}

#[async_trait::async_trait]
impl tools::ApprovalStore for MockApprovalStore {
    async fn record_pending(&self, req: tools::ApprovalRequest) -> util::AppResult<()> {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending.retain(|r| r.function_call_id != req.function_call_id); // upsert 幂等
        pending.push(req);
        Ok(())
    }

    async fn list_pending(
        &self,
        tenant_id: uuid::Uuid,
        session_id: Option<uuid::Uuid>,
    ) -> util::AppResult<Vec<tools::ApprovalRequest>> {
        Ok(self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|r| r.tenant_id == tenant_id && session_id.is_none_or(|s| r.session_id == s))
            .cloned()
            .collect())
    }

    async fn take_decision(
        &self,
        function_call_id: &str,
    ) -> util::AppResult<Option<tools::ApprovalDecision>> {
        // 取走即消费删行（与 approval 域真实语义同款——不再以未决形态回流收件箱）；
        // 无决定不删（未决行保留可寻址回填——真实 store 同款条件 DELETE）
        let decision = self
            .decisions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(function_call_id);
        if decision.is_some() {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|r| r.function_call_id != function_call_id);
        }
        Ok(decision)
    }

    async fn decide(
        &self,
        request_id: uuid::Uuid,
        decision: tools::ApprovalDecision,
    ) -> util::AppResult<bool> {
        let call_id = self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.request_id == request_id)
            .map(|r| r.function_call_id.clone());
        match call_id {
            Some(id) => {
                self.decisions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(id, decision);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn decide_by_call(
        &self,
        function_call_id: &str,
        decision: tools::ApprovalDecision,
    ) -> util::AppResult<bool> {
        let exists = self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|r| r.function_call_id == function_call_id);
        if exists {
            self.decisions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(function_call_id.to_string(), decision);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn pending_count(&self, tenant_id: uuid::Uuid) -> util::AppResult<u64> {
        Ok(self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|r| r.tenant_id == tenant_id)
            .count() as u64)
    }

    async fn ownership(
        &self,
        request_id: uuid::Uuid,
    ) -> util::AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.request_id == request_id)
            .map(|r| (r.tenant_id, r.owner_user_id, r.session_id)))
    }

    async fn ownership_by_call(
        &self,
        function_call_id: &str,
    ) -> util::AppResult<Option<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>> {
        Ok(self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.function_call_id == function_call_id)
            .map(|r| (r.tenant_id, r.owner_user_id, r.session_id)))
    }

    async fn cancel_pending(&self, function_call_id: &str) -> util::AppResult<bool> {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let before = pending.len();
        pending.retain(|r| r.function_call_id != function_call_id);
        Ok(pending.len() != before)
    }
}

/// install_default/reset_default 是进程级单例：用到全局 mock 的测试须持此锁串行执行，
/// 防并行测试的 reset 清掉他测试刚 install 的 mock（表现为 ProviderFactory 走真实上游）。
/// tokio Mutex：guard 需跨 await 持有（cover 整个 run 过程）。
static MOCK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 构造一份完整 AgentDeps（SQLite + 本地对象存储 + 内存审批/工具）。
async fn setup(
    registry: tools::ToolRegistry,
    approvals: Option<Arc<dyn tools::ApprovalStore>>,
) -> AgentDeps {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("SQLite 夹具失败：{e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败：{e}"));
    let root = std::env::temp_dir().join(format!("adk-ag-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("临时目录失败：{e}"));
    let storage_cfg = config::StorageSection {
        backend: "local".into(),
        endpoint: root.display().to_string(),
        bucket: String::new(),
    };
    // TranscriptStore 不实现 Clone（DbSessionService 持所有权），构造两份等价实例
    let store1 =
        storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let store2 =
        storage::ObjectStorage::new(&storage_cfg).unwrap_or_else(|e| panic!("对象存储失败：{e}"));
    let transcript = Arc::new(transcript::TranscriptStore::new(db.clone(), store1));
    let sessions = Arc::new(session_store::DbSessionService::new(
        db.clone(),
        transcript::TranscriptStore::new(db.clone(), store2),
    ));
    let source = DbModelSource::new(db.clone(), Arc::new(FixedKeyProvider([7u8; 32])));
    let resolver = Arc::new(ModelResolver::new(Arc::new(source)));
    AgentDeps {
        db,
        transcript,
        sessions,
        resolver,
        tools: Arc::new(agent::StaticToolset::new(Arc::new(registry))),
        attachments: Arc::new(attachments::AttachmentNormalizer::new(
            attachments::NormalizeConfig::default(),
        )),
        governor: Arc::new(tools::OutputGovernor::new(
            2048,
            util_redact::Redactor::new(),
        )),
        approvals,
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

/// seed 租户 + 用户行（sessions.owner_user_id 有 FK → users.id）+ 默认团队（会话与
/// 供应商的 team_id 外键）；返回团队 id。
async fn seed_tenant_and_user(
    db: &db_core::Database,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
) -> uuid::Uuid {
    db_entities::tenants::ActiveModel {
        created_by: sea_orm::Set(None),
        id: Set(tenant),
        name: Set("测试租户".into()),
        brand_ref: Set(None),
        created_at: Set(chrono::Utc::now()),

        status: Set(1),
    }
    .insert(db.conn())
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
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed users 失败：{e}"));
    let team = db_entities::fixtures::seed_team(db.conn(), tenant, owner).await;
    db_entities::fixtures::seed_provider(db.conn(), tenant, team, owner).await;
    team
}

/// seed 一条 llm_providers + llm_models 默认行（信封加密 api_key，capabilities 含窗口）。
async fn seed_default_model(
    db: &db_core::Database,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    team: uuid::Uuid,
) -> uuid::Uuid {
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
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed llm_providers 失败：{e}"));
    db_entities::llm_models::ActiveModel {
        id: Set(model_id),
        tenant_id: Set(tenant),
        provider_id: Set(provider_id),
        model_key: Set("mock-model".into()),
        display_name: Set("Mock 模型".into()),
        capabilities: Set(Some(serde_json::json!({
            "context_window": 128_000u64,
            "thinking": true,
            "vision": false,
            "max_output": 4096u64,
        }))),
        default_chat_model_id: Set(Some(model_id)),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed llm_models 失败：{e}"));
    model_id
}

/// 预建 sessions 行（transcript.append 与 Runner 的 get_for_identity 都依赖）。
async fn create_session(
    sessions: &session_store::DbSessionService,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    session: uuid::Uuid,
) {
    sessions
        .create(adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("session 创建失败：{e}"));
}

fn run_input(run_id: &str, text: &str) -> RunInput {
    RunInput {
        run_id: run_id.into(),
        trace_id: format!("trace-{run_id}"),
        messages: vec![wire::dto::RunMessage {
            role: "user".into(),
            text: text.into(),
        }],
        attachments: vec![],
        model_override: None,
        thinking: false,
    }
}

// ---- MockLlm 脚本构件 ----

fn partial_text(text: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.partial = true;
    r.turn_complete = false; // 流式语义：partial 帧不是 turn 末尾（否则 LlmAgent 提前收流）
    r
}

fn final_text(text: &str, usage: Option<UsageMetadata>) -> LlmResponse {
    let mut r = LlmResponse::new(Content::new("model").with_text(text));
    r.turn_complete = true;
    r.usage_metadata = usage;
    r
}

fn final_call(name: &str, args: serde_json::Value, call_id: &str) -> LlmResponse {
    let mut r = LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: name.into(),
            args,
            id: Some(call_id.into()),
            thought_signature: None,
        }],
    });
    r.turn_complete = false; // 有工具调用 → 下一迭代
    r
}

fn usage_15() -> Option<UsageMetadata> {
    Some(UsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 5,
        total_token_count: 15,
        ..Default::default()
    })
}

/// 轮询直到 sink 满足谓词或超时（run 在 spawn 中执行时的时序同步点）。
async fn wait_for(sink: &SharedSink, pred: impl Fn(&SseEvent) -> bool, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if sink.snapshot().iter().any(&pred) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sink.snapshot().iter().any(&pred)
}

// ---------------------------------------------------------------------------
// 用例：无外部依赖的轻量路径
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_without_model_binding_fails_not_panics() {
    let deps = setup(tools::ToolRegistry::new(), None).await; // 无 seed → 三级解析全空
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    let res = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-nm", "你好"),
            &mut sink,
        )
        .await;
    let err = match res {
        Err(e) => e,
        // 若环境意外装配出模型（不应发生），退而求其次验证有输出
        Ok(()) => panic!("无模型绑定时 run 必须失败"),
    };
    let env: util::ErrorEnvelope = (&err).into();
    assert_eq!(
        env.code,
        util::ErrorCode::MODEL_UNAVAILABLE,
        "模型解析失败精确归 4301（审查 I4-1：原死断言恒不命中 MODEL_UNAVAILABLE 分支）"
    );
    // 审查 I-1：装配失败必须向 sink 补发 RunError 终态帧——http-api 桥接任务收到终态
    // 帧才关流，否则客户端 SSE 永不 EOF。装配段在 RunStarted 之前，RunError 应为
    // 唯一（即末帧）事件。
    let evs = sink.snapshot();
    assert!(
        matches!(&evs.last(), Some(SseEvent::RunError { run_id, .. }) if run_id.as_str() == "run-nm"),
        "装配失败必须补发 RunError 终态帧且为末帧，实际 {evs:?}"
    );
    assert_eq!(
        evs.len(),
        1,
        "装配失败路径仅补发一帧 RunError，不得混入其他事件，实际 {evs:?}"
    );
    // 租约释放兜底（审查 C2）：装配期 `?` 提前返回不得泄漏租约，同 owner 立即可再 run
    let held = svc.deps().leases.is_held(session).await;
    assert!(!held, "run 失败后租约必须已释放，实际仍被持有（泄漏）");
}

/// B1（R1 界面验收）根因回归：装配失败（真机「未配置模型」首启形态）路径下用户
/// 消息必须落 transcript——原实现用户消息持久化完全托付 Runner 流内写入（codec
/// 行），装配失败流未创建即不落，刷新回放只剩一条 run_error、用户气泡消失。
#[tokio::test]
async fn assembly_failure_persists_user_message_for_replay() {
    let deps = setup(tools::ToolRegistry::new(), None).await; // 无 seed → 装配失败
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    let res = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-b1", "你好"),
            &mut sink,
        )
        .await;
    assert!(res.is_err(), "无模型绑定 run 必须失败");
    let rows = svc
        .deps()
        .transcript
        .read(session, 0, 100)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    // 用户消息行与 Runner codec 行同形（MESSAGE + role=USER + 正文 text），恰一行：
    // 缺失即 B1 复现，重复即失败补写未查重
    let user_rows: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == EventKind::MESSAGE && r.role == Some(EventRole::USER))
        .collect();
    let shape: Vec<(i16, Option<i16>)> = rows.iter().map(|r| (r.kind, r.role)).collect();
    assert_eq!(
        user_rows.len(),
        1,
        "装配失败用户消息恰落一行（刷新回放可见），实际行形 {shape:?}"
    );
    assert_eq!(
        user_rows[0].text.as_deref(),
        Some("你好"),
        "用户消息行存原文，实际 {user_rows:?}"
    );
    // 回放顺序：用户消息行先于 run_error 行（刷新后消息在上、错误条在下）
    let err_ord = rows
        .iter()
        .find(|r| r.kind == EventKind::RUN_ERROR)
        .map(|r| r.ordinal);
    let user_ord = user_rows[0].ordinal;
    assert!(
        err_ord.is_some_and(|e| user_ord < e),
        "用户消息行必须先于 run_error 行落库，user ordinal {user_ord}、error ordinal {err_ord:?}"
    );
}

/// B1 修复的查重守护：模型流内错误（流已建立、Runner 的 user turn codec 行已写）
/// 时，host 失败补写必须查重跳过——用户消息恰一行，不得出现双气泡。
#[tokio::test]
async fn model_stream_error_keeps_user_message_exactly_once() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(
        llm::test_support::MockLlm::new("mock-err", vec![vec![final_text("不应到达", None)]])
            .with_error_at_turn(
                0,
                adk_core::AdkError::new(
                    adk_core::ErrorComponent::Model,
                    adk_core::ErrorCategory::Unavailable,
                    "mock-upstream-down",
                    "模拟上游故障",
                ),
            ),
    );
    llm::test_support::install_default(mock.clone());
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    let res = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-err", "你好"),
            &mut sink,
        )
        .await;
    llm::test_support::reset_default();
    assert!(res.is_err(), "模型流内错误 run 必须失败");
    let rows = svc
        .deps()
        .transcript
        .read(session, 0, 100)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    let user_rows: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == EventKind::MESSAGE && r.role == Some(EventRole::USER))
        .collect();
    let shape: Vec<(i16, Option<i16>)> = rows.iter().map(|r| (r.kind, r.role)).collect();
    assert_eq!(
        user_rows.len(),
        1,
        "流内错误用户消息恰一行（Runner 已写、host 补写查重跳过），实际行形 {shape:?}"
    );
    assert_eq!(
        user_rows[0].text.as_deref(),
        Some("你好"),
        "流内错误用户消息行存原文，实际 {user_rows:?}"
    );
}

#[tokio::test]
async fn cancel_without_run_returns_false() {
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let svc = AgentService::new(deps);
    let got = svc
        .cancel(tenant, owner, session)
        .await
        .unwrap_or_else(|e| panic!("cancel 不应报错：{e}"));
    assert!(
        !got,
        "无活跃 run 时 cancel 返回 false（RUN_NOT_ACTIVE 由调用方转 4101）"
    );
}

#[tokio::test]
async fn steer_without_run_errors() {
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let svc = AgentService::new(deps);
    let res = svc.steer(tenant, owner, session, "改用中文".into()).await;
    assert!(res.is_err(), "无活跃 run 时 steer 必须报错（4101 语义）");
}

#[tokio::test]
async fn persisted_rows_use_expected_kinds() {
    // 落库 kind 常量映射的静态校验（§4.1 表）
    assert_eq!(EventKind::RUN_STARTED, 11);
    assert_eq!(EventKind::RUN_FINISHED, 12);
    assert_eq!(EventKind::RUN_ERROR, 13);
    assert_eq!(EventKind::RUN_INTERRUPTED, 14);
    assert_eq!(EventKind::APPROVAL_REQUESTED, 15);
    assert_eq!(EventKind::MESSAGE, 1);
    assert_eq!(EventKind::TOOL_CALL, 2);
    assert_eq!(EventKind::TOOL_RESULT, 3);
    assert_eq!(EventKind::USAGE, 5);
    assert_eq!(EventKind::STEER, 10);
}

// ---------------------------------------------------------------------------
// 用例：审批桥回路（不经 Runner）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_bridge_polls_store_and_resolves_decision() {
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let tenant_id = uuid::Uuid::now_v7();
    let bridge = tools::AdkConfirmationBridge::new(
        store.clone(),
        tools::ApprovalCtx {
            tenant_id,
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: uuid::Uuid::now_v7(),
            run_id: "run-x".into(),
        },
    );
    let req = ToolConfirmationRequest {
        tool_name: "shell".into(),
        function_call_id: Some("call-9".into()),
        args: serde_json::json!({ "command": "ls" }),
        acting: None,
        origin: None,
        evidence: vec![],
    };
    let handle = tokio::spawn(async move { bridge.decide(&req).await });
    // 等 record_pending 登记（轮询 pending_count）
    let mut request_id = None;
    for _ in 0..100 {
        let pend = store
            .list_pending(tenant_id, None)
            .await
            .unwrap_or_else(|e| panic!("list_pending 失败：{e}"));
        if let Some(first) = pend.first() {
            request_id = Some(first.request_id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let request_id = request_id.unwrap_or_else(|| panic!("桥必须先把确认登记为 pending"));
    // REST approve 回填 → 桥轮询取到 → 返回 Approve
    let ok = store
        .decide(
            request_id,
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("decide 失败：{e}"));
    assert!(ok, "存在的 request_id 回填应成功");
    let decision = handle
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败：{e}"))
        .unwrap_or_else(|e| panic!("桥 decide 失败：{}", e.message));
    assert_eq!(decision, adk_core::ToolConfirmationDecision::Approve);
}

/// 终审 F1 真实链路（agent 层）：桥 decide 挂起（真实 call_id）→ 按 call 键回填
/// 决定（SSE functionCallId 寻址，REST approve 端点同款调用）→ 桥轮询取到 Approve。
#[tokio::test]
async fn approval_bridge_resolves_decision_via_call_id() {
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let tenant_id = uuid::Uuid::now_v7();
    let bridge = tools::AdkConfirmationBridge::new(
        store.clone(),
        tools::ApprovalCtx {
            tenant_id,
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: uuid::Uuid::now_v7(),
            run_id: "run-f1".into(),
        },
    )
    .with_poll_interval(Duration::from_millis(10));
    let req = ToolConfirmationRequest {
        tool_name: "shell".into(),
        function_call_id: Some("call-f1".into()),
        args: serde_json::json!({ "command": "rm -rf /tmp/x" }),
        acting: None,
        origin: None,
        evidence: vec![],
    };
    let handle = tokio::spawn(async move { bridge.decide(&req).await });
    // 等桥按 call_id 登记 pending（轮询 ownership_by_call 命中）
    let mut seen = false;
    for _ in 0..200 {
        if store
            .ownership_by_call("call-f1")
            .await
            .unwrap_or(None)
            .is_some()
        {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen, "桥必须先按 call_id 登记 pending");
    // 查无的 call_id 回填落 false（4101 幂等语义）
    let miss = store
        .decide_by_call(
            "call-ghost",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or(true);
    assert!(!miss, "查无 call_id 回填应失败");
    // REST approve 按 call 键写回 → 桥轮询取到 → 放行
    let wrote = store
        .decide_by_call("call-f1", tools::ApprovalDecision::Approve { answer: None })
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
    assert!(wrote, "按 call_id 写回决定应成功");
    let decision = handle
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败：{e}"))
        .unwrap_or_else(|e| panic!("桥 decide 失败：{}", e.message));
    assert_eq!(decision, adk_core::ToolConfirmationDecision::Approve);
}

/// 审批无超时（docs/approval-timeout-semantics.md）：桥 decide 无内建 deadline、
/// 不自动 Deny——等待项一直存活到用户决定（旧实现超时 Deny + cancel_pending 会把
/// 挂起调用变成无法回填的孤儿，真机 15 分钟后点允许全部 4101 的根因之一）。
#[tokio::test]
async fn approval_bridge_waits_without_denying() {
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let tenant_id = uuid::Uuid::now_v7();
    let bridge = tools::AdkConfirmationBridge::new(
        store.clone(),
        tools::ApprovalCtx {
            tenant_id,
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: uuid::Uuid::now_v7(),
            run_id: "run-y".into(),
        },
    )
    .with_poll_interval(Duration::from_millis(20));
    let req = ToolConfirmationRequest {
        tool_name: "shell".into(),
        function_call_id: Some("call-t".into()),
        args: serde_json::json!({ "command": "rm -rf /" }),
        acting: None,
        origin: None,
        evidence: vec![],
    };
    let handle = tokio::spawn(async move { bridge.decide(&req).await });
    // 远超旧超时窗（150ms）后仍在等待：无内建 deadline、pending 行保留
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !handle.is_finished(),
        "超时窗过后桥必须仍在等待——绝不自动 Deny"
    );
    let left = store
        .pending_count(tenant_id)
        .await
        .unwrap_or_else(|e| panic!("pending_count 失败：{e}"));
    assert_eq!(left, 1, "等待行保留——REST approve 回填的寻址事实源");
    // 用户决定到达才返回
    store
        .decide_by_call(
            "call-t",
            tools::ApprovalDecision::Deny {
                reason: "危险命令".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
    let decision = handle
        .await
        .unwrap_or_else(|e| panic!("桥任务 join 失败：{e}"))
        .unwrap_or_else(|e| panic!("桥 decide 失败：{}", e.message));
    assert_eq!(
        decision,
        adk_core::ToolConfirmationDecision::Deny,
        "决定（非超时）才返回 Deny"
    );
}

#[tokio::test]
async fn service_approve_forwards_to_store() {
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let request_id = uuid::Uuid::now_v7();
    store
        .record_pending(tools::ApprovalRequest {
            request_id,
            tenant_id: uuid::Uuid::now_v7(),
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: uuid::Uuid::now_v7(),
            run_id: "run-z".into(),
            function_call_id: "call-1".into(),
            tool: "shell".into(),
            preview: "{}".into(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap_or_else(|e| panic!("record_pending 失败：{e}"));
    let deps = setup(tools::ToolRegistry::new(), Some(store.clone())).await;
    let svc = AgentService::new(deps);
    let got = svc
        .approve(
            uuid::Uuid::now_v7(),
            request_id,
            tools::ApprovalDecision::Deny {
                reason: "危险命令".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("approve 失败：{e}"));
    assert!(got, "存在的 request_id 审批应成功");
    let taken = store
        .take_decision("call-1")
        .await
        .unwrap_or_else(|e| panic!("take_decision 失败：{e}"));
    assert_eq!(
        taken,
        Some(tools::ApprovalDecision::Deny {
            reason: "危险命令".into()
        }),
        "决定已写入桥的轮询通道"
    );
}

// ---------------------------------------------------------------------------
// 用例：同会话连续两个 run 的上下文纯度（审查 C1）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn second_run_context_stays_clean() {
    // 双写共存下，session_events 同时存 Runner codec 行与翻译层业务行；读路径
    // （SessionService::load）跳过业务行后，第二次 run 的模型请求不得出现：
    // ① 业务行被当 other-agent 上下文的 "[​] said:" 包装回灌；
    // ② RUN_ERROR/RUN_INTERRUPTED/STEER 等业务行垃圾文本。
    // 正常回放（codec 行，author=root）的第一次回答全文允许出现且仅一次。
    let _mock_guard = MOCK_LOCK.lock().await;
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-clean",
        vec![
            vec![final_text("第一次回答全文", usage_15())],
            vec![final_text("第二次回答", usage_15())],
        ],
    ));
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));
    {
        let mut sink = SharedSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("run-a", "第一问"),
            &mut sink,
        )
        .await
        .unwrap_or_else(|e| panic!("run1 应成功：{e}"));
    }
    {
        let mut sink = SharedSink::default();
        svc.run(
            tenant,
            team,
            owner,
            session,
            run_input("run-b", "第二问"),
            &mut sink,
        )
        .await
        .unwrap_or_else(|e| panic!("run2 应成功：{e}"));
    }
    llm::test_support::reset_default();

    let recorded = mock.recorded();
    assert!(
        recorded.len() >= 2,
        "两次 run 各一次模型调用，实际 {} 次",
        recorded.len()
    );
    let second = &recorded[recorded.len() - 1];
    let texts: Vec<String> = second
        .contents
        .iter()
        .flat_map(|c| {
            c.parts.iter().filter_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            })
        })
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("第二问")),
        "用户第二问必须在请求里，实际 {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("said:")),
        "不得出现 other-agent（[] said:）包装的业务行回灌，实际 {texts:?}"
    );
    let replays = texts
        .iter()
        .filter(|t| t.contains("第一次回答全文"))
        .count();
    assert!(
        replays <= 1,
        "第一次回答全文最多正常回放一次，实际 {replays} 次（>1 即业务行污染）"
    );
    for junk in [
        "RUN_ERROR",
        "RUN_INTERRUPTED",
        "用户取消",
        "上游中断",
        "steer",
    ] {
        assert!(
            !texts.iter().any(|t| t.contains(junk)),
            "run 生命周期垃圾文本「{junk}」不得进入模型请求，实际 {texts:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 用例：全链路（install 全局 mock，段内串行避免脚本互踩）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_run_lifecycle_tools_steer_and_cancel() {
    // 全局 mock 与其他 install_default 测试互斥（段内串行避免脚本互踩）
    let _mock_guard = MOCK_LOCK.lock().await;
    // ========= 段 1：基础全链路（text_delta 顺序、tool 之外的最小面） =========
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-1",
        // 流式累积语义：partial 带前缀增量、终态帧只带未发后缀（真实流式 provider 行为；
        // LlmAgent 将两帧累积为全文落库，终态事件经 EventTextDeltas 剥前缀补发后缀）
        vec![vec![
            partial_text("你好"),
            final_text("，我是助手", usage_15()),
        ]],
    ));
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));
    let sink = SharedSink::default();
    let svc1 = svc.clone();
    let sink1 = sink.clone();
    let in1 = run_input("run-1", "你好");
    let handle = tokio::spawn(async move {
        let mut s = sink1;
        svc1.run(tenant, team, owner, session, in1, &mut s).await
    });
    let res = handle
        .await
        .unwrap_or_else(|e| panic!("run1 join 失败：{e}"));
    res.unwrap_or_else(|e| panic!("run1 应成功：{e:?} | sink={:?}", sink.snapshot()));
    let evs = sink.snapshot();
    assert!(
        matches!(&evs[0], SseEvent::RunStarted { run_id } if run_id.as_str() == "run-1"),
        "首事件必为 RunStarted，实际 {:?}",
        evs.first()
    );
    assert!(
        matches!(&evs[evs.len() - 1], SseEvent::RunFinished { run_id } if run_id.as_str() == "run-1"),
        "末事件必为 RunFinished，实际 {:?}",
        evs.last()
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, SseEvent::TextDelta { delta } if delta.as_str() == "你好")),
        "partial 文本以增量下发"
    );
    // 审查 I1：终态经 EventTextDeltas 换算补发未发后缀"，我是助手"
    assert!(
        evs.iter()
            .any(|e| matches!(e, SseEvent::TextDelta { delta } if delta.as_str() == "，我是助手")),
        "终态补发未发后缀增量；sink={evs:?}"
    );
    if !evs
        .iter()
        .any(|e| matches!(e, SseEvent::ContextUsage { .. }))
    {
        let dumped = svc
            .deps()
            .transcript
            .read(session, 0, 1000)
            .await
            .unwrap_or_default();
        panic!(
            "usage 未翻译为 ContextUsage；sink={evs:?}；rows={:?}",
            dumped
                .iter()
                .map(|r| (r.kind, r.text.clone(), r.meta.clone()))
                .collect::<Vec<_>>()
        );
    }
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SseEvent::TextDelta { delta } if delta == "你好，我是助手")),
        "终态不整段重发（后缀已剥前缀）"
    );
    // 落库：业务 kind 全数在案（Runner 的 codec 行与 agent 翻译行并存，用包含断言）
    let rows = svc
        .deps()
        .transcript
        .read(session, 0, 1000)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    // 客户端按 SSE 拼接的正文 == transcript 落库全文（审查 I1 收敛断言）。
    // 翻译层业务行以 meta=None 区别于 Runner codec 行（RowMeta；partial 事件行也占 MESSAGE）
    let sse_text: String = evs
        .iter()
        .filter_map(|e| match e {
            SseEvent::TextDelta { delta } => Some(delta.as_str().to_string()),
            _ => None,
        })
        .collect();
    let msg_text = rows
        .iter()
        .find(|r| r.kind == EventKind::MESSAGE && r.meta.is_none())
        .and_then(|r| r.text.clone())
        .unwrap_or_else(|| panic!("翻译层 MESSAGE 业务行必落库"));
    assert_eq!(
        sse_text, msg_text,
        "SSE 拼接正文必须等于落库全文（I1：非流式补发全文/流式补发后缀）"
    );
    let kinds: Vec<i16> = rows.iter().map(|r| r.kind).collect();
    for k in [
        EventKind::RUN_STARTED,
        EventKind::RUN_FINISHED,
        EventKind::MESSAGE,
        EventKind::USAGE,
    ] {
        assert!(kinds.contains(&k), "kind {k} 必须落库，实际 {kinds:?}");
    }
    let msg_texts: Vec<String> = rows
        .iter()
        .filter(|r| r.kind == EventKind::MESSAGE)
        .filter_map(|r| r.text.clone())
        .collect();
    assert!(
        msg_texts.iter().any(|t| t.contains("我是助手")),
        "MESSAGE 行存完整正文，实际 {msg_texts:?}"
    );
    assert!(
        rows.iter().any(|r| r.kind == EventKind::USAGE
            && r.input_tokens == Some(10)
            && r.output_tokens == Some(5)),
        "USAGE 行带 token 列"
    );
    // 请求录制：用户消息注入模型请求
    let recorded = mock.recorded();
    assert!(
        !recorded.is_empty()
            && recorded[0].contents.iter().any(|c| c
                .parts
                .iter()
                .any(|p| matches!(p, Part::Text { text } if text.contains("你好")))),
        "用户消息应注入模型请求"
    );
    llm::test_support::reset_default();

    // ========= 段 2：工具调用 + steer 注入 =========
    let deps = setup(
        {
            let mut reg = tools::ToolRegistry::new();
            reg.register(Arc::new(EchoTool {
                delay: Duration::from_millis(300),
            }));
            reg
        },
        None,
    )
    .await;
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(
        llm::test_support::MockLlm::new(
            "mock-2",
            vec![
                vec![final_call(
                    "echo",
                    serde_json::json!({ "q": "hi" }),
                    "call-a",
                )],
                vec![
                    partial_text("收到steer"),
                    // 流式累积语义：终态帧只带未发后缀（partial 已发前缀"收到steer"）
                    final_text("，处理完成", usage_15()),
                ],
            ],
        )
        .with_chunk_delay(Duration::from_millis(120)),
    );
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));
    let sink = SharedSink::default();
    let svc2 = svc.clone();
    let sink2 = sink.clone();
    let in2 = run_input("run-2", "调用工具");
    let handle = tokio::spawn(async move {
        let mut s = sink2;
        svc2.run(tenant, team, owner, session, in2, &mut s).await
    });
    let got_call = wait_for(
        &sink,
        |e| matches!(e, SseEvent::ToolCallStarted { tool, .. } if tool.as_str() == "echo"),
        Duration::from_secs(10),
    )
    .await;
    assert!(got_call, "工具调用必须产生 ToolCallStarted（超时未现）");
    // 工具执行窗口内 steer（不打断 run）
    let steer_id = svc
        .steer(tenant, owner, session, "改用中文回答".into())
        .await
        .unwrap_or_else(|e| panic!("活跃 run 的 steer 不应失败：{e}"));
    assert!(!steer_id.is_empty());
    let res = tokio::time::timeout(Duration::from_secs(30), handle)
        .await
        .unwrap_or_else(|_| panic!("run2 超时未完成"))
        .unwrap_or_else(|e| panic!("run2 join 失败：{e}"));
    res.unwrap_or_else(|e| panic!("run2 应成功：{e}"));
    let evs = sink.snapshot();
    assert!(
        evs.iter().any(|e| matches!(
            e,
            SseEvent::ToolCallFinished { call_id, is_error, .. } if call_id.as_str() == "call-a" && !*is_error
        )),
        "工具结果下发 ToolCallFinished（is_error=false）"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, SseEvent::RunFinished { run_id } if run_id.as_str() == "run-2")),
        "run2 正常收尾"
    );
    // steer 注入断言：下一次模型请求 contents 携带注入文本
    let recorded = mock.recorded();
    assert!(
        recorded.len() >= 2,
        "工具回合后必有第二次模型调用，实际 {} 次",
        recorded.len()
    );
    let turn2 = &recorded[1];
    assert!(
        turn2.contents.iter().any(|c| c
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text { text } if text.contains("改用中文回答")))),
        "steer 文本必须注入后续模型请求，实际 contents={:?}",
        turn2.contents
    );
    // 客户端按 SSE 拼接的正文 == 落库全文（审查 I1，三段场景逐一验证）
    let rows = svc
        .deps()
        .transcript
        .read(session, 0, 1000)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    let sse_text: String = evs
        .iter()
        .filter_map(|e| match e {
            SseEvent::TextDelta { delta } => Some(delta.as_str().to_string()),
            _ => None,
        })
        .collect();
    let msg_text = rows
        .iter()
        .find(|r| r.kind == EventKind::MESSAGE && r.meta.is_none())
        .and_then(|r| r.text.clone())
        .unwrap_or_else(|| panic!("翻译层 MESSAGE 业务行必落库"));
    assert_eq!(sse_text, msg_text, "段 2 SSE 拼接正文 == 落库全文");
    // STEER 落库（流内 steering 事件翻译行；I3 后 service.steer 不再直接落行）
    assert!(
        rows.iter().any(|r| r.kind == EventKind::STEER),
        "steer 必须落 STEER 行"
    );
    assert!(
        rows.iter()
            .any(|r| r.kind == EventKind::TOOL_CALL && r.text.as_deref() == Some("echo")),
        "TOOL_CALL 行落工具名"
    );
    llm::test_support::reset_default();

    // ========= 段 3：cancel 中断活跃 run =========
    let deps = setup(
        {
            let mut reg = tools::ToolRegistry::new();
            reg.register(Arc::new(EchoTool {
                delay: Duration::from_millis(800),
            }));
            reg
        },
        None,
    )
    .await;
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-3",
        vec![vec![final_call(
            "echo",
            serde_json::json!({ "q": "bye" }),
            "call-b",
        )]],
    ));
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));
    let sink = SharedSink::default();
    let svc3 = svc.clone();
    let sink3 = sink.clone();
    let in3 = run_input("run-3", "调用工具");
    let handle = tokio::spawn(async move {
        let mut s = sink3;
        svc3.run(tenant, team, owner, session, in3, &mut s).await
    });
    let got_call = wait_for(
        &sink,
        |e| matches!(e, SseEvent::ToolCallStarted { tool, .. } if tool.as_str() == "echo"),
        Duration::from_secs(10),
    )
    .await;
    assert!(got_call, "run3 工具启动（超时未现）");
    let cancelled = svc
        .cancel(tenant, owner, session)
        .await
        .unwrap_or_else(|e| panic!("cancel 不应报错：{e}"));
    assert!(cancelled, "活跃 run 的 cancel 必须命中");
    // 幂等（审查 M7）：并发二次 cancel 只有一次 true——cancelled 标记已置，直接 false
    let again = svc
        .cancel(tenant, owner, session)
        .await
        .unwrap_or_else(|e| panic!("二次 cancel 不应报错：{e}"));
    assert!(!again, "同一活跃 run 的第二次 cancel 必须返回 false");
    let res = tokio::time::timeout(Duration::from_secs(20), handle)
        .await
        .unwrap_or_else(|_| panic!("cancel 后 run 未终止"))
        .unwrap_or_else(|e| panic!("run3 join 失败：{e}"));
    // 取消后 run 终止；错误形态（Cancelled → RunError）或干净结束均可接受
    let _ = res;
    let evs = sink.snapshot();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SseEvent::RunFinished { run_id } if run_id.as_str() == "run-3")),
        "取消后不应发 RunFinished"
    );
    // RUN_INTERRUPTED 行已落库（run 任务收尾写入，真实 run_id；I3 后 cancel 不直接落行）
    let rows = svc
        .deps()
        .transcript
        .read(session, 0, 1000)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    assert!(
        rows.iter().any(|r| r.kind == EventKind::RUN_INTERRUPTED),
        "取消必须落 RUN_INTERRUPTED 行"
    );
    llm::test_support::reset_default();
}

// ---------------------------------------------------------------------------
// 用例：终态收尾清场不受 emit 失败短路影响（终审必修项①）
// ---------------------------------------------------------------------------

/// SSE 客户端中途断连模拟：首事件（RunStarted）放行让 run 活到收尾区，
/// 其后 send 恒失败——流内 deliver 与三臂终态 emit 全部走失败路径。
struct DieAfterFirstSink(bool);

#[async_trait::async_trait]
impl EventSink for DieAfterFirstSink {
    async fn send(&mut self, _ev: SseEvent) -> util::AppResult<()> {
        if !self.0 {
            self.0 = true;
            return Ok(());
        }
        Err(util::AppError::Internal("SSE 客户端断连".into()))
    }
}

#[tokio::test]
async fn emit_failure_at_finalization_still_clears_pending() {
    // 终审必修项①：三臂终态 emit 失败（`?` 短路）不得跳过审批 pending 清场。
    // 夹具：run 前手动登记一条本会话幽灵 pending（桥超时 Deny 兜底之外的残留形态，
    // clear_pending_approvals 是其唯一清理点），sink 中途断连后 run 必以 Err 收场，
    // 断言收尾清场仍把 pending 取消干净（list_pending 空）。
    let _mock_guard = MOCK_LOCK.lock().await;
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let deps = setup(tools::ToolRegistry::new(), Some(store.clone())).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-drop",
        vec![vec![final_text("正常回答", None)]],
    ));
    llm::test_support::install_default(mock);
    let svc = AgentService::new(deps);
    store
        .record_pending(tools::ApprovalRequest {
            request_id: uuid::Uuid::now_v7(),
            tenant_id: tenant,
            owner_user_id: uuid::Uuid::now_v7(),
            session_id: session,
            run_id: "run-drop".into(),
            function_call_id: "call-ghost".into(),
            tool: "shell".into(),
            preview: "{}".into(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap_or_else(|e| panic!("record_pending 失败：{e}"));
    let before = store
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending 失败：{e}"));
    assert_eq!(before.len(), 1, "夹具前置：本会话幽灵 pending 已登记");

    let mut sink = DieAfterFirstSink(false);
    let res = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-drop", "你好"),
            &mut sink,
        )
        .await;
    llm::test_support::reset_default();
    assert!(res.is_err(), "sink 中途断连时 run 必须以 Err 收场");
    let left = store
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending 失败：{e}"));
    assert!(
        left.is_empty(),
        "终态 emit 失败短路后收尾清场必须已取消 pending（终审必修项①），残留 {left:?}"
    );
}

// ---------------------------------------------------------------------------
// C2 修复端到端：ask_user 挂起 → SSE 审批事件 → REST 同款回填 → resume 恢复
// （真实 Runner 装配：builtin ask_user 工具经 registry 注入 AgentDeps.tools，
// 审批等待表经 AgentDeps.approvals——与生产 serve 装配同构）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ask_user_hold_emits_approval_then_resume_completes() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let store: Arc<dyn tools::ApprovalStore> = Arc::new(MockApprovalStore::default());
    let mut registry = tools::ToolRegistry::new();
    registry.register(builtin_tools::ask_user_tool(Some(store.clone())));
    let deps = setup(registry, Some(store.clone())).await;
    let probe_db = deps.db.clone();
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    // 脚本：run1 触发 ask_user 调用（挂起）；run2 在恢复后回答
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-ask",
        vec![
            vec![final_call(
                "ask_user",
                serde_json::json!({ "question": "继续执行吗？" }),
                "call-hold-1",
            )],
            vec![final_text("已获用户确认，任务继续", usage_15())],
        ],
    ));
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));

    // —— run1：工具挂起 → SSE approval_requested + 挂起终态（不清等待表）——
    let mut sink1 = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-hold", "问一下用户"),
        &mut sink1,
    )
    .await
    .unwrap_or_else(|e| panic!("挂起 run 应正常收尾（非错误）：{e}"));
    let evs1 = sink1.snapshot();
    assert!(
        evs1.iter().any(|ev| matches!(
            ev,
            SseEvent::ApprovalRequested {
                function_call_id,
                tool,
                ..
            } if function_call_id == "call-hold-1" && tool == "ask_user"
        )),
        "挂起 run 必须产生 SSE approval_requested（C2：此前等待表无条目、事件不产生），实际 {evs1:?}"
    );
    assert!(
        evs1.iter().any(|ev| matches!(
            ev,
            SseEvent::ToolCallFinished {
                call_id,
                is_error,
                ..
            } if call_id == "call-hold-1" && !*is_error
        )),
        "挂起结果不得误报 is_error（挂起是审批回路中间态）"
    );
    assert!(
        evs1.iter().any(|ev| matches!(
            ev,
            SseEvent::RunInterrupted { reason, .. }
                if reason == wire::RUN_HELD_REASON
        )),
        "挂起收尾的终态必须携带稳定标记（前端据此保留审批卡）"
    );
    // 挂起 run 收尾不清等待表：条目存活可寻址回填（C2：原实现收尾即清场 → 4101）
    let pending = store
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending 失败：{e}"));
    assert_eq!(pending.len(), 1, "挂起收尾后等待表条目必须存活");
    assert_eq!(pending[0].function_call_id, "call-hold-1");

    // —— REST approve 端点同款回填（前端审批卡真实调用形态）——
    let wrote = store
        .decide_by_call(
            "call-hold-1",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败：{e}"));
    assert!(wrote, "按 SSE functionCallId 回填决定应成功");

    // —— run2：空文本 resume run → 框架 RESUME HELD CALLS 重新 dispatch → 工具消费
    //    决定返回确认 → 模型继续 → run_finished ——
    let mut sink2 = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-resume", ""),
        &mut sink2,
    )
    .await
    .unwrap_or_else(|e| panic!("resume run 应正常收尾：{e}"));
    let evs2 = sink2.snapshot();
    assert!(
        evs2.iter().any(|ev| matches!(
            ev,
            SseEvent::ToolCallFinished {
                call_id,
                is_error,
                ..
            } if call_id == "call-hold-1" && !*is_error
        )),
        "resume run 中挂起调用被重新 dispatch 并以确认结果收尾，实际 {evs2:?}"
    );
    assert!(
        evs2.iter()
            .any(|ev| matches!(ev, SseEvent::RunFinished { .. })),
        "决定消费后 run 正常完成，实际 {evs2:?}"
    );
    // 决定已被工具消费（take-or-consume）：再次回填落 false（幂等语义）
    let replay = store
        .decide_by_call(
            "call-hold-1",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("二次回填失败：{e}"));
    assert!(
        !replay,
        "决定已被 resume 消费，迟到回填落 false（MockApprovalStore 的 take 消费语义）"
    );

    // —— transcript 平台面：恢复轮产出必须追加落库（真机断链"恢复轮不落平台面"
    //    的锁定断言）——挂起轮 RUN_INTERRUPTED 行之后的行全部属于 resume run，
    //    必含 run_started/tool_result/message/run_finished 且无二次审批事件。
    let rows = db_entities::session_events::Entity::find()
        .filter(db_entities::session_events::Column::SessionId.eq(session))
        .order_by_asc(db_entities::session_events::Column::Ordinal)
        .all(probe_db.read_conn())
        .await
        .unwrap_or_else(|e| panic!("transcript 查询失败：{e}"));
    let held_end = rows
        .iter()
        .position(|r| r.kind == EventKind::RUN_INTERRUPTED)
        .unwrap_or_else(|| panic!("挂起轮必须以 RUN_INTERRUPTED 行收尾"));
    let recovery = &rows[held_end + 1..];
    let kinds: Vec<i16> = recovery.iter().map(|r| r.kind).collect();
    for kind in [
        EventKind::RUN_STARTED,
        EventKind::TOOL_RESULT,
        EventKind::MESSAGE,
        EventKind::RUN_FINISHED,
    ] {
        assert!(
            recovery.iter().any(|r| r.kind == kind),
            "恢复轮 transcript 必须追加 kind={kind} 行（产出落平台面），实际 {kinds:?}"
        );
    }
    assert!(
        !recovery
            .iter()
            .any(|r| r.kind == EventKind::APPROVAL_REQUESTED),
        "恢复轮消费决定后不得二次停靠（二次 approval_requested = 决定未消费回归），实际 {kinds:?}"
    );
    llm::test_support::reset_default();
}

/// NEW-1 跨节点 deny 决定消费差分回归锁（WSL 第三轮真验缺陷）：决定在**非执行
/// 节点**回填（独立 ApprovalGateImpl 实例写库——进程内宽视图分裂的最小同构形态）
/// → resume 轮必须消费 deny（tool_call_finished is_error + run_finished、二次停靠
/// =0），不得静默按普通续轮跑。修复前执行节点恢复扫描 has_decision 对残留 pending
/// 恒 false（决定侧镜像桥只查本节点内存）→ held call 不重派 → 静默续轮。
#[tokio::test]
async fn ask_user_hold_resume_consumes_cross_node_deny_decision() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    // 执行节点 gate（node A）：原生收件箱服务装配 + 注入 agent deps（生产装配形态
    // ——RunConfig.approval_store 经 native_service().approval_store() 回环本 gate）
    let gate_a = Arc::new(approval::ApprovalGateImpl::new(deps.db.clone()));
    gate_a
        .init_approval_service(None)
        .unwrap_or_else(|e| panic!("原生审批服务装配失败：{e}"));
    deps.approvals = Some(gate_a.clone());
    // ask_user 工具挂同一 gate（锚测试同款——工具体经 hold_or_take_decision 停靠）
    let mut registry = tools::ToolRegistry::new();
    registry.register(builtin_tools::ask_user_tool(Some(
        gate_a.clone() as Arc<dyn tools::ApprovalStore>
    )));
    deps.tools = Arc::new(agent::StaticToolset::new(Arc::new(registry)));
    // 非执行节点 gate（node B）：同一 DB、独立内存宽视图——跨节点 deny 的落点
    let gate_b = Arc::new(approval::ApprovalGateImpl::new(deps.db.clone()));

    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    // 脚本：run1 触发 ask_user 停靠；run2 在 deny 消费后续文收尾
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-ask-deny",
        vec![
            vec![final_call(
                "ask_user",
                serde_json::json!({ "question": "执行破坏性操作？" }),
                "call-xnode-1",
            )],
            vec![final_text("用户已拒绝，停止操作", usage_15())],
        ],
    ));
    llm::test_support::install_default(mock.clone());
    let svc = Arc::new(AgentService::new(deps));

    // —— run1（node A 执行）：ask_user 停靠 → approval_requested + held 终态 ——
    let mut sink1 = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-hold", "问一下用户"),
        &mut sink1,
    )
    .await
    .unwrap_or_else(|e| panic!("停靠 run 应正常收尾（非错误）：{e}"));
    let evs1 = sink1.snapshot();
    assert!(
        evs1.iter().any(|ev| matches!(
            ev,
            SseEvent::ApprovalRequested {
                function_call_id,
                tool,
                ..
            } if function_call_id == "call-xnode-1" && tool == "ask_user"
        )),
        "停靠 run 必须产生 SSE approval_requested，实际 {evs1:?}"
    );
    let pending = gate_a
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending 失败：{e}"));
    assert_eq!(pending.len(), 1, "停靠后等待表条目存活");

    // —— 跨节点 deny（node B 回填——独立 Tables）：决策落共享 DB，A 内存不知情 ——
    let wrote = gate_b
        .decide_by_call(
            "call-xnode-1",
            tools::ApprovalDecision::Deny {
                reason: "太危险了".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("跨节点 deny 回填失败：{e}"));
    assert!(wrote, "非执行节点 deny 回填成功（决策已持久化）");

    // —— run2（空文本 resume，node A 执行）：deny 必须被消费——
    //    tool_call_finished(is_error:true)（deny 语义到达模型）→ run_finished；
    //    不得静默普通续轮（无 tool_call_finished 的 text-only 续轮 = 修复前形态），
    //    不得二次停靠（approval_requested 复现 = 决定未消费）——
    let mut sink2 = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-resume", ""),
        &mut sink2,
    )
    .await
    .unwrap_or_else(|e| panic!("resume run 应正常收尾：{e}"));
    let evs2 = sink2.snapshot();
    assert!(
        evs2.iter().any(|ev| matches!(
            ev,
            SseEvent::ToolCallFinished {
                call_id,
                is_error,
                ..
            } if call_id == "call-xnode-1" && *is_error
        )),
        "跨节点 deny 必须经恢复轮以工具错误结果送达模型（NEW-1 核心断言），实际 {evs2:?}"
    );
    assert!(
        evs2.iter()
            .any(|ev| matches!(ev, SseEvent::RunFinished { .. })),
        "deny 消费后 resume run 正常完成，实际 {evs2:?}"
    );
    assert!(
        !evs2
            .iter()
            .any(|ev| matches!(ev, SseEvent::ApprovalRequested { .. })),
        "恢复轮不得二次停靠（deny 已消费），实际 {evs2:?}"
    );

    // 消费侧收口：执行节点宽视图/收件箱收敛——收件箱无 open 请求（跨节点 deny
    // 残留 pending 幽灵卡的收口断言）、窄等待表决定行已消费
    let inbox = gate_a
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox_by_session 失败：{e}"));
    assert!(
        inbox.is_empty(),
        "deny 消费后收件箱无幽灵条目（WSL 第三轮 CROSS 臂残留形态），实际 {inbox:?}"
    );
    let replay = gate_b
        .decide_by_call(
            "call-xnode-1",
            tools::ApprovalDecision::Deny {
                reason: "迟到拒绝".into(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("二次回填失败：{e}"));
    assert!(!replay, "决定已消费，迟到回填落 false（幂等）");
    llm::test_support::reset_default();
}

/// 评审 I-3（直替验收补锁）："租约 acquire → None → 4002 Conflict"连接段（service.rs
/// run ①）。夹具先经同一桥接为会话占坑（模拟首 run 持有中），再以另一发起用户发起
/// 第二 run：桥接 current 门返回 None，调用方必须精确归 4002 会话冲突
/// （ErrorCode::SESSION_CONFLICT）；且失败 run 不得触碰持有者 guard（第三者仍被挡
/// ——若失败路径误释放，第三者会放行进装配段归 4301 模型不可用，断言即分叉探针）。
#[tokio::test]
async fn run_with_held_session_lease_returns_conflict_4002() {
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let holder = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let _team = seed_tenant_and_user(&deps.db, tenant, holder).await;
    create_session(&deps.sessions, tenant, holder, session).await;
    // 占坑：同桥接先取 guard（600s 与生产 LEASE_TTL 同量级——持有者身份即首 run 发起用户）
    deps.leases
        .acquire(session, holder, Duration::from_secs(600))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("空闲会话占坑必须成功"));
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    let res = svc
        .run(
            tenant,
            uuid::Uuid::now_v7(), // 会话归属团队（4002 冲突用例：租约前置即败，不触工具面）
            uuid::Uuid::now_v7(), // 第二 run 发起用户（会话已被占用）
            session,
            run_input("run-4002", "你好"),
            &mut sink,
        )
        .await;
    let err = res
        .err()
        .unwrap_or_else(|| panic!("会话被占用时 run 必须失败"));
    let env: util::ErrorEnvelope = (&err).into();
    assert_eq!(
        env.code,
        util::ErrorCode::SESSION_CONFLICT,
        "租约 acquire None 必须精确归 4002 会话冲突"
    );
    // 失败 run 不误伤：持有者 guard 未被释放，第三者再试仍 4002
    let res2 = svc
        .run(
            tenant,
            uuid::Uuid::now_v7(), // 会话归属团队（4002 冲突用例：租约前置即败，不触工具面）
            uuid::Uuid::now_v7(),
            session,
            run_input("run-4002b", "你好"),
            &mut sink,
        )
        .await;
    let err2 = res2
        .err()
        .unwrap_or_else(|| panic!("持有未释放时第三者 run 必须仍冲突"));
    let env2: util::ErrorEnvelope = (&err2).into();
    assert_eq!(
        env2.code,
        util::ErrorCode::SESSION_CONFLICT,
        "第三者 run 仍 4002（失败路径未误释放持有者 guard）"
    );
}

/// 记录型 ToolsetSource：记录 tools_for 收到的 (team, tenant)，返回空聚合工具集。
struct RecordingToolsetSource {
    calls: std::sync::Mutex<Vec<(uuid::Uuid, uuid::Uuid)>>,
}

#[async_trait::async_trait]
impl agent::ToolsetSource for RecordingToolsetSource {
    async fn tools_for(
        &self,
        team_id: uuid::Uuid,
        tenant_id: uuid::Uuid,
    ) -> util::AppResult<std::sync::Arc<agent::TeamTools>> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((team_id, tenant_id));
        Ok(std::sync::Arc::new(agent::TeamTools {
            toolset: Arc::new(tools::ToolRegistry::new()) as Arc<dyn adk_core::Toolset>,
            skill_prompt_chars: 0,
        }))
    }
}

/// 工具集按团队解析（组织基座 Task 3.1）：AgentDeps.tools 为 ToolsetSource 时，
/// run 的 team_id/tenant_id 入参原样到达 tools_for——装配面由团队决定。
#[tokio::test]
async fn team_toolset_source_is_used() {
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let source = std::sync::Arc::new(RecordingToolsetSource {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    deps.tools = source.clone();
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let svc = AgentService::new(deps);
    let mut sink = SharedSink::default();
    // 无模型绑定 → run 失败（4301），但 tools_for 已在装配期被消费
    let _ = svc
        .run(
            tenant,
            team,
            owner,
            session,
            run_input("run-team-src", "你好"),
            &mut sink,
        )
        .await;
    let calls = source
        .calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        calls,
        vec![(team, tenant)],
        "tools_for 收到的 (team, tenant) 必须与 run 入参一致，实际 {calls:?}"
    );
}

// ---------------------------------------------------------------------------
// HA H2：attended durable 镜像 + 接管续跑
// ---------------------------------------------------------------------------

/// 在线 run 镜像面：deps.attended_runs=Some 时 run 经 durable begin/claim/finish
/// 落 InMemoryRunStore——执行完成即 Completed（节点不再持有未完结 run，恢复面
/// 无可认领对象=无复活面）。
#[tokio::test]
async fn attended_run_mirrors_to_durable_store() {
    // 全局 mock 与其他 install_default 测试互斥（MOCK_LOCK 串行）
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    deps.attended_runs = Some(Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-a",
        Duration::from_secs(60),
    )));
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-attended",
        vec![vec![final_text("镜像轮完成", usage_15())]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    svc.run(
        tenant,
        team,
        owner,
        session,
        run_input("run-att-1", "你好"),
        &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("镜像轮 run 失败：{e}"));
    llm::test_support::reset_default();

    // durable store 侧：恰一条 attended run，状态 Completed（业务 run_id 随
    // idempotency_key 落 input JSON）
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1, "attended 队列恰一条镜像 run");
    assert_eq!(
        records[0].state,
        adk_core::run_store::RunState::Completed,
        "收尾 settle 后镜像 run 必为 Completed"
    );
    assert!(
        records[0]
            .input
            .get("run_id")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s == "run-att-1"),
        "业务 run_id 随 input JSON 落库（恢复面复原依赖）"
    );
}

/// 接管续跑：崩溃节点 begin 后「死」（claim 租约过期不 settle）→ 恢复节点认领
/// 过期租约 run → resume_run（补答 + 空 user turn 续跑）→ durable Completed +
/// SSE 终态可达（attempt+1 可观测）。
#[tokio::test]
async fn resume_run_takes_over_expired_claim() {
    // 全局 mock 与其他 install_default 测试互斥（MOCK_LOCK 串行）
    let _mock_guard = MOCK_LOCK.lock().await;
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    let _model = seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;

    // 崩溃节点：begin 认领（租约 50ms）后「死」——不 settle
    let crashed = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-crash",
        Duration::from_millis(50),
    );
    let _crashed_claim = crashed
        .begin(tenant, owner, session, &run_input("run-res-1", "你好"))
        .await
        .unwrap_or_else(|e| panic!("崩溃节点 begin 失败：{e}"))
        .unwrap_or_else(|| panic!("空队列 begin 必须认领到本 run"));
    // 租约过期 → 恢复节点认领（单赢家 fencing；attempt 已计 1）
    tokio::time::sleep(Duration::from_millis(120)).await;
    let recovery = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_secs(60),
    );
    let claimed = store
        .claim(
            agent::ATTENDED_QUEUE,
            "node-recovery",
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("恢复认领失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("过期租约 run 必须可再认领"));
    assert_eq!(
        claimed.record.attempt, 2,
        "恢复 claim 计 attempt+1（崩溃原始 + 恢复）"
    );

    // 恢复节点续跑：restore_run_input 复原（messages 不复原）→ resume_run
    let svc = AgentService::new(deps);
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-resume",
        vec![vec![final_text("恢复续跑完成", None)]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    let input = agent::restore_run_input(&claimed.record)
        .ok_or_else(|| util::AppError::Internal("输入复原失败".into()))
        .unwrap_or_else(|e| panic!("输入复原失败：{e}"));
    svc.resume_run(
        tenant, team, owner, session, &recovery, claimed, &input, &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("接管续跑失败：{e}"));
    llm::test_support::reset_default();

    // durable 侧：Completed 收口（不再有可认领对象——恢复收敛无复活面）
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1, "队列仍恰一条");
    assert_eq!(
        records[0].state,
        adk_core::run_store::RunState::Completed,
        "接管续跑收口 Completed"
    );
    // SSE 终态：恢复面下发 RunFinished（bus sink 语义——客户端无感迁移面）
    assert!(
        sink.snapshot().iter().any(
            |ev| matches!(ev, wire::SseEvent::RunFinished { run_id } if run_id == "run-res-1")
        ),
        "恢复续跑必须下发 RunFinished 终态帧"
    );
}

// ---------------------------------------------------------------------------
// HA H2 返工（评审 B-1/M-2/M-3/m4 回归锁）
// ---------------------------------------------------------------------------

/// 测试替身：claim 可注入失败（M-2 降级路径触发器），其余全委派 InMemoryRunStore；
/// 捕获 enqueue 落库的 durable run id（孤儿行断言寻址）。
struct FlakyClaimStore {
    inner: adk_core::run_store::InMemoryRunStore,
    fail_claim: std::sync::atomic::AtomicBool,
    last_enqueued: std::sync::Mutex<Option<String>>,
}

impl FlakyClaimStore {
    fn failing_claim() -> Arc<Self> {
        Arc::new(Self {
            inner: adk_core::run_store::InMemoryRunStore::new(),
            fail_claim: std::sync::atomic::AtomicBool::new(true),
            last_enqueued: std::sync::Mutex::new(None),
        })
    }
}

#[async_trait::async_trait]
impl adk_core::DurableRunStore for FlakyClaimStore {
    async fn enqueue(
        &self,
        run: adk_core::run_store::NewRun,
    ) -> adk_core::Result<adk_core::run_store::Enqueued> {
        let enqueued = self.inner.enqueue(run).await?;
        if let Some(record) = enqueued.record() {
            *self.last_enqueued.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(record.run_id.clone());
        }
        Ok(enqueued)
    }

    async fn claim(
        &self,
        queue: &str,
        worker: &str,
        ttl: Duration,
    ) -> adk_core::Result<Option<adk_core::run_store::ClaimedRun>> {
        if self.fail_claim.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(None); // 注入：claim 永远落空（降级路径触发器）
        }
        self.inner.claim(queue, worker, ttl).await
    }

    async fn heartbeat(&self, run_id: &str, epoch: u64, ttl: Duration) -> adk_core::Result<bool> {
        self.inner.heartbeat(run_id, epoch, ttl).await
    }

    async fn set_checkpoint(
        &self,
        run_id: &str,
        epoch: u64,
        checkpoint: adk_core::run_store::RunCheckpointRef,
    ) -> adk_core::Result<()> {
        self.inner.set_checkpoint(run_id, epoch, checkpoint).await
    }

    async fn wait(
        &self,
        run_id: &str,
        epoch: u64,
        until: Option<chrono::DateTime<chrono::Utc>>,
    ) -> adk_core::Result<()> {
        self.inner.wait(run_id, epoch, until).await
    }

    async fn wake(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.wake(run_id).await
    }

    async fn finish(
        &self,
        run_id: &str,
        epoch: u64,
        outcome: adk_core::run_store::RunOutcome,
    ) -> adk_core::Result<adk_core::run_store::RunRecord> {
        self.inner.finish(run_id, epoch, outcome).await
    }

    async fn request_cancel(&self, run_id: &str) -> adk_core::Result<()> {
        self.inner.request_cancel(run_id).await
    }

    async fn get(&self, run_id: &str) -> adk_core::Result<Option<adk_core::run_store::RunRecord>> {
        self.inner.get(run_id).await
    }

    async fn list(
        &self,
        filter: adk_core::run_store::RunFilter,
    ) -> adk_core::Result<Vec<adk_core::run_store::RunRecord>> {
        self.inner.list(filter).await
    }

    async fn prune(&self, finished_before: chrono::DateTime<chrono::Utc>) -> adk_core::Result<u64> {
        self.inner.prune(finished_before).await
    }
}

/// B-1 回归锁：guard 残留期 claim **不判死**——持有等待（心跳续租）零增量
/// attempt，guard 释放后行仍 Running、attempt 不再增长，resume 可正常收口。
#[tokio::test]
async fn guard_residual_hold_waits_without_attempt_burn() {
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    )));
    deps.leases = leases.clone();
    deps.attended_runs = None; // resume 走显式参数（本测锁恢复面）
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;

    // 旧节点残留 guard（run 进行中宕机的残留形态——600s TTL 不续租）
    let guard = leases
        .acquire(session, owner, Duration::from_secs(600))
        .await
        .unwrap_or_else(|e| panic!("guard 获取失败：{e}"))
        .unwrap_or_else(|| panic!("空库 guard 必须获取成功"));

    // 崩溃节点 begin（租约 60ms）→「死」不 settle
    let crashed = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-crash",
        Duration::from_millis(60),
    );
    let _ = crashed
        .begin(tenant, owner, session, &run_input("run-b1", "你好"))
        .await
        .unwrap_or_else(|e| panic!("崩溃节点 begin 失败：{e}"));
    tokio::time::sleep(Duration::from_millis(90)).await;
    // 恢复节点 claim（attempt 1→2；此刻 guard 仍被残留持有——评审 B-1 缺陷位）
    let claimed = store
        .claim(
            agent::ATTENDED_QUEUE,
            "node-recovery",
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("恢复认领失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("过期租约 run 必须可再认领"));
    assert_eq!(claimed.record.attempt, 2, "恢复 claim 计 attempt 2");

    // 150ms 后释放 guard（模拟旧节点终局）；持有等待 cap 2s ≫ 150ms → 必 true
    let release_leases = leases.clone();
    let release_guard = guard;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = release_leases.release(release_guard).await;
    });
    let recovery = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_secs(60),
    );
    let released = recovery
        .hold_until_guard_release(leases.as_ref(), &claimed, session, Duration::from_secs(2))
        .await;
    assert!(released, "guard 释放后持有等待必须返回 true（进 resume）");

    // 核心断言：行未判死（仍 Running）且 attempt 未再增长（持有等待零增量）
    let record = store
        .get(&claimed.record.run_id)
        .await
        .unwrap_or_else(|e| panic!("durable get 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("run 行必须存在"));
    assert_eq!(
        record.state,
        adk_core::run_store::RunState::Running,
        "guard 残留期持有等待不得判死（评审 B-1 缺陷位：两 claim 烧尽 max_attempts）"
    );
    assert_eq!(record.attempt, 2, "持有等待零增量 attempt");
}

/// F-1 回归锁（原 B-1 负面臂口径修正）：等待超限（guard 长持不放）放弃 claim
/// 时 **显式收口 Cancelled 终态**——裸放弃不成立：框架 claim 对 attempt≥
/// max_attempts 且租约过期的行走 EXHAUST 静默转 Failed（无 SSE 无终态行），
/// 旧口径「行留 Running 租约到期可再认领自愈」只在前一个 TTL 窗内成立。
#[tokio::test]
async fn guard_residual_wait_cap_settles_cancelled_not_silent_death() {
    let deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    )));
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let _team = seed_tenant_and_user(&deps.db, tenant, owner).await;

    let guard = leases
        .acquire(session, owner, Duration::from_secs(600))
        .await
        .unwrap_or_else(|e| panic!("guard 获取失败：{e}"))
        .unwrap_or_else(|| panic!("空库 guard 必须获取成功"));
    let crashed = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-crash",
        Duration::from_millis(60),
    );
    let _ = crashed
        .begin(tenant, owner, session, &run_input("run-b1b", "你好"))
        .await
        .unwrap_or_else(|e| panic!("崩溃节点 begin 失败：{e}"));
    tokio::time::sleep(Duration::from_millis(90)).await;
    let claimed = store
        .claim(
            agent::ATTENDED_QUEUE,
            "node-recovery",
            Duration::from_secs(60),
        )
        .await
        .unwrap_or_else(|e| panic!("恢复认领失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("过期租约 run 必须可再认领"));

    // guard 全程不释放，cap 120ms → 超限（false），且行已收口 Cancelled
    //（recovery 租约 150ms → hold 轮询量子 50ms，测试时延受控）
    let recovery = agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_millis(150),
    );
    let released = recovery
        .hold_until_guard_release(
            leases.as_ref(),
            &claimed,
            session,
            Duration::from_millis(120),
        )
        .await;
    assert!(!released, "guard 长持下等待必须超限放弃");
    let _ = leases.release(guard).await;
    // 核心断言（F-1）：放弃 ≠ 裸弃——显式终态 Cancelled，杜绝框架 EXHAUST 静默
    // 判死路径（attempt 已烧尽的裸弃行在租约到期后被静默转 Failed、零事件）
    let record = store
        .get(&claimed.record.run_id)
        .await
        .unwrap_or_else(|e| panic!("durable get 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("run 行必须存在"));
    assert_eq!(
        record.state,
        adk_core::run_store::RunState::Cancelled,
        "等待超限必须显式收口 Cancelled（裸放弃会被框架 EXHAUST 静默判死，F-1）"
    );
}

/// M-2 回归锁：begin 降级路径（claim 落空）不留孤儿非终态行——降级前
/// request_cancel 直接转 Cancelled 终态（无假性 4002、无幽灵续跑面）。
#[tokio::test]
async fn begin_degradation_marks_durable_cancelled() {
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let flaky = FlakyClaimStore::failing_claim();
    let store: Arc<dyn adk_core::DurableRunStore> = flaky.clone();
    deps.attended_runs = Some(Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-a",
        Duration::from_secs(60),
    )));
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();

    // claim 注入失败 → begin 走降级 Ok(None)（run 照常执行但不持久）
    let degraded = svc
        .deps()
        .attended_runs
        .as_ref()
        .unwrap_or_else(|| panic!("attended 已装配"))
        .begin(tenant, owner, session, &run_input("run-m2", "你好"))
        .await
        .unwrap_or_else(|e| panic!("降级 begin 不应报错：{e}"));
    assert!(degraded.is_none(), "claim 注入失败必须降级 Ok(None)");

    // 核心断言：enqueue 过的行已转 Cancelled 终态（无孤儿非终态行）
    let durable_run_id = flaky
        .last_enqueued
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_else(|| panic!("enqueue 必须已落行（降级发生在 claim 段）"));
    let record = store
        .get(&durable_run_id)
        .await
        .unwrap_or_else(|e| panic!("durable get 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("降级前行已 enqueue 落库"));
    assert_eq!(
        record.state,
        adk_core::run_store::RunState::Cancelled,
        "降级必须收敛孤儿行为 Cancelled 终态（无假性 4002/幽灵续跑面）"
    );
}

/// M-3 回归锁：执行节点已死面——本地无活跃 runtime（fired=false）时 cancel 仍
/// 按会话补落 request_cancel 到非终态 durable 行（恢复 worker 的取消检随后
/// finish Cancelled，用户已取消的 run 不被复活）。
#[tokio::test]
async fn cancel_marks_durable_row_when_local_runtime_missed() {
    // 执行节点（node-a）：deps 带 attended_runs，begin 后「死」（不 settle）
    let mut deps_a = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let durable = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-a",
        Duration::from_secs(600), // 长租约=run 进行中
    ));
    deps_a.attended_runs = Some(durable.clone());
    let svc_a = AgentService::new(deps_a);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc_a.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc_a.deps().db, tenant, owner, team).await;
    create_session(&svc_a.deps().sessions, tenant, owner, session).await;
    let _claim = durable
        .begin(tenant, owner, session, &run_input("run-m3", "你好"))
        .await
        .unwrap_or_else(|e| panic!("执行节点 begin 失败：{e}"))
        .unwrap_or_else(|| panic!("begin 必须认领"));

    // 取消落点节点（node-b）：同 attended store、**无本地 runtime**（执行节点
    // 已死的形态）——cancel fired=false 但必须补落 request_cancel
    let mut deps_b = setup(tools::ToolRegistry::new(), None).await;
    deps_b.attended_runs = Some(durable.clone());
    let svc_b = AgentService::new(deps_b);
    let fired = svc_b
        .cancel(tenant, owner, session)
        .await
        .unwrap_or_else(|e| panic!("cancel 失败：{e}"));
    assert!(
        !fired,
        "无本地 runtime 时 interrupt 必未命中（M-3 缺陷位前提）"
    );

    // 核心断言：非终态 durable 行已带 cancel_requested（恢复 worker 取消检随后
    // finish Cancelled——不复活）
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1, "attended 队列恰一条");
    assert!(
        records[0].cancel_requested,
        "cancel fired=false 必须补落 request_cancel（评审 M-3 缺陷位）"
    );
    assert!(
        !records[0].state.is_terminal(),
        "request_cancel 标记后行交由恢复面收敛（此处仍非终态属正常）"
    );
}

/// F-8 回归锁：enqueue↔claim↔cancel 三方毫秒竞态——用户 cancel（M-3 补落路径）
/// 可把仍 Queued 的行直接转 Cancelled 终态（框架 request_cancel 对 Queued 即
/// 终态化），begin 的 claim 排空随之得 Ok(None)。修复前降级放行 = 已取消 run
/// 在本节点照常执行（心跳对终态行恒错误、lost 旗标永不置位——取消丢失）；
/// 修复后降级段回读行态再判，Cancelled 必须中止本地执行（Err 上抛）。
#[tokio::test]
async fn begin_aborts_when_durable_row_cancelled_in_enqueue_claim_window() {
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();

    // 竞态前置：同幂等键（业务 run_id）的行已 enqueue 且被 cancel 直转终态
    let input = run_input("run-f8", "你好");
    let new_run = adk_core::run_store::NewRun::new(
        agent::ATTENDED_QUEUE,
        tenant.to_string(),
        owner.to_string(),
        "root",
        serde_json::json!({ "run_id": input.run_id, "messages": input.messages }),
    )
    .with_session_id(session.to_string())
    .with_idempotency_key(input.run_id.clone());
    let seeded = store
        .enqueue(new_run)
        .await
        .unwrap_or_else(|e| panic!("种子 enqueue 失败：{} {}", e.code, e.message));
    let seeded = seeded
        .record()
        .unwrap_or_else(|| panic!("种子行必须 Created"))
        .clone();
    store
        .request_cancel(&seeded.run_id)
        .await
        .unwrap_or_else(|e| panic!("种子行 cancel 失败：{} {}", e.code, e.message));

    // begin（同幂等键）→ enqueue 命中 Existing（Cancelled 行）→ claim 排空得
    // None → 降级段回读行态：修复前此处 Ok(None) 放行，修复后 Err 中止
    let durable =
        agent::AttendedDurable::without_backlog(store.clone(), "node-a", Duration::from_secs(60));
    let res = durable.begin(tenant, owner, session, &input).await;
    let err = match res {
        Ok(_) => panic!("行已取消时 begin 必须 Err 中止本地执行（F-8 竞态取消丢失锁）"),
        Err(e) => e,
    };
    assert!(
        matches!(err, util::AppError::Conflict(_)),
        "中止错误归 Conflict（会话冲突段），实际：{err:?}"
    );
    // 行保持 Cancelled 终态（未被复活为非终态孤儿）
    let record = store
        .get(&seeded.run_id)
        .await
        .unwrap_or_else(|e| panic!("durable get 失败：{} {}", e.code, e.message))
        .unwrap_or_else(|| panic!("行必须存在"));
    assert_eq!(
        record.state,
        adk_core::run_store::RunState::Cancelled,
        "已取消行必须保持终态"
    );
}

/// m4 回归锁：带未答工具调用的接管续跑**零二次执行**——崩溃残留形态（model
/// function_call 事件已落库、无 function_response）：resume_run 经
/// recover_unanswered_calls 以 outcome_unknown 补答后直接收尾，工具执行计数
/// 保持 0（对照 goal worker_test 的带账本面——attended 链无账本同成立）。
#[tokio::test]
async fn resume_answers_unanswered_calls_without_reexecution() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct CountingTool {
        count: Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl adk_core::Tool for CountingTool {
        fn name(&self) -> &str {
            "counting_echo"
        }
        fn description(&self) -> &str {
            "计数回显（二次执行探针）"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::json!({ "echo": args }))
        }
    }
    let mut registry = tools::ToolRegistry::new();
    registry.register(Arc::new(CountingTool {
        count: count.clone(),
    }) as Arc<dyn adk_core::Tool>);

    let mut deps = setup(registry, None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let recovery = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_secs(60),
    ));
    deps.attended_runs = None; // resume 走显式参数
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;

    // 崩溃残留形态造数：model function_call 事件已落库、无 function_response
    //（执行节点在工具应答前宕机的历史投影）
    let mut ev = adk_core::Event::new("inv-ledger-1");
    ev.author = "model".into();
    ev.llm_response.content = Some(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "counting_echo".into(),
            args: serde_json::json!({ "x": 1 }),
            id: Some("call-1".into()),
            thought_signature: None,
        }],
    });
    use adk_session::SessionService as _;
    svc.deps()
        .sessions
        .append_event(&session.to_string(), ev)
        .await
        .unwrap_or_else(|e| panic!("未答调用事件落库失败：{e}"));

    // durable 行（begin 认领——恢复面同构入参）
    let claimed = recovery
        .begin(tenant, owner, session, &run_input("run-rec-1", ""))
        .await
        .unwrap_or_else(|e| panic!("begin 失败：{e}"))
        .unwrap_or_else(|| panic!("空队列 begin 必须认领"));

    // 接管续跑：补答 call-1（无账本 → outcome_unknown）→ 收尾；工具零执行
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-recover",
        vec![vec![final_text("恢复收尾", None)]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    let input = agent::restore_run_input(&claimed.record)
        .ok_or_else(|| util::AppError::Internal("输入复原失败".into()))
        .unwrap_or_else(|e| panic!("输入复原失败：{e}"));
    svc.resume_run(
        tenant, team, owner, session, &recovery, claimed, &input, &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("接管续跑失败：{e}"));
    llm::test_support::reset_default();

    // 核心断言：工具执行计数为 0（补答零二次执行）
    assert_eq!(
        count.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "恢复面补答后工具不得二次执行（评审 m4 缺口）"
    );
    // durable 收口 Completed
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].state,
        adk_core::run_store::RunState::Completed,
        "接管续跑收口 Completed"
    );
}

/// F-1/F-2 回归锁：resume 时 guard 冲突（hold 观测与 acquire 之间的 TOCTOU 窗
/// ——周期接管扫描短暂持有）**不判死不烧 attempt**：回持有等待（claim 心跳续
/// 租）直至 guard 释放后正常续跑收口 Completed。
#[tokio::test]
async fn resume_guard_conflict_reholds_then_completes() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    )));
    deps.leases = leases.clone();
    deps.attended_runs = None; // resume 走显式参数（本测锁恢复面）
    // resume 内层 hold 轮询量子 = lease_ttl/3：150ms → 50ms（测试时延受控）
    deps.lease_ttl = Duration::from_millis(150);
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;

    // 前置持有（F-2 TOCTOU 形态：resume acquire 时 guard 仍被短暂持有）；
    // 150ms 后释放（周期接管扫描软释放的测试等价）
    let guard = leases
        .acquire(session, owner, Duration::from_secs(600))
        .await
        .unwrap_or_else(|e| panic!("guard 获取失败：{e}"))
        .unwrap_or_else(|| panic!("空库 guard 必须获取成功"));
    let release_leases = leases.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = release_leases.release(guard).await;
    });

    // 恢复节点 begin（claim attempt=1；ttl 150ms → hold 心跳续租不脱租约）
    let recovery = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_millis(150),
    ));
    let claimed = recovery
        .begin(tenant, owner, session, &run_input("run-f1", "你好"))
        .await
        .unwrap_or_else(|e| panic!("begin 失败：{e}"))
        .unwrap_or_else(|| panic!("空队列 begin 必须认领"));

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-f1",
        vec![vec![final_text("恢复收口", None)]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    let input = agent::restore_run_input(&claimed.record)
        .ok_or_else(|| util::AppError::Internal("输入复原失败".into()))
        .unwrap_or_else(|e| panic!("输入复原失败：{e}"));
    svc.resume_run(
        tenant, team, owner, session, &recovery, claimed, &input, &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("guard 冲突必须回持有等待后正常续跑（F-1/F-2）：{e}"));
    llm::test_support::reset_default();

    // 核心断言：零 attempt 再烧（attempt==1）且显式收口 Completed（非静默判死）
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].state,
        adk_core::run_store::RunState::Completed,
        "guard 冲突回持有等待后必须正常收口（F-1：不静默判死）"
    );
    assert_eq!(
        records[0].attempt, 1,
        "持有等待零增量 attempt（F-1：不再烧）"
    );
}

/// F-3 回归锁：跨节点取消对存活 run 生效——cancel 落点节点（node-b）无本地
/// runtime（fired=false → M-3 补落 request_cancel），执行节点（node-a）心跳
/// ≤ttl/3 见旗标置 lost，lost watcher 本地 interrupt 收流：run 中断收尾、
/// durable 行 Cancelled（旧缺陷形态：run 照常跑完 + Completed 收口，用户拿
/// 4101 幂等回执但计费完整发生）。
#[tokio::test]
async fn cross_node_cancel_interrupts_live_run() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps_a = setup(
        {
            let mut reg = tools::ToolRegistry::new();
            reg.register(Arc::new(EchoTool {
                delay: Duration::from_millis(800),
            }));
            reg
        },
        None,
    )
    .await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    // 心跳 ttl 60ms → 见旗标 ≤20ms；lost watcher 100ms 轮询
    let durable = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-a",
        Duration::from_millis(60),
    ));
    deps_a.attended_runs = Some(durable.clone());
    let svc_a = Arc::new(AgentService::new(deps_a));
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc_a.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc_a.deps().db, tenant, owner, team).await;
    create_session(&svc_a.deps().sessions, tenant, owner, session).await;

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-f3",
        vec![vec![final_call(
            "echo",
            serde_json::json!({ "q": "跨节点取消" }),
            "call-f3",
        )]],
    ));
    llm::test_support::install_default(mock.clone());
    let sink = SharedSink::default();
    let svc_run = svc_a.clone();
    let sink_run = sink.clone();
    let handle = tokio::spawn(async move {
        let mut s = sink_run;
        svc_run
            .run(
                tenant,
                team,
                owner,
                session,
                run_input("run-f3", "调用工具"),
                &mut s,
            )
            .await
    });
    let got_call = wait_for(
        &sink,
        |e| matches!(e, SseEvent::ToolCallStarted { tool, .. } if tool.as_str() == "echo"),
        Duration::from_secs(10),
    )
    .await;
    assert!(got_call, "run 工具启动（超时未现）");

    // 取消落点节点（node-b）：同 durable store、无本地 runtime（跨节点形态）
    let mut deps_b = setup(tools::ToolRegistry::new(), None).await;
    deps_b.attended_runs = Some(durable.clone());
    let svc_b = AgentService::new(deps_b);
    let fired = svc_b
        .cancel(tenant, owner, session)
        .await
        .unwrap_or_else(|e| panic!("cancel 不应报错：{e}"));
    assert!(
        !fired,
        "取消落点节点无本地 runtime，fired 必为 false（M-3 补落前提）"
    );

    // 核心断言 1：执行节点 run 被中断终止（不再跑完）
    let _ = tokio::time::timeout(Duration::from_secs(20), handle)
        .await
        .unwrap_or_else(|_| panic!("跨节点取消后执行节点 run 未终止（F-3 缺陷位）"))
        .unwrap_or_else(|e| panic!("run join 失败：{e}"));
    llm::test_support::reset_default();
    let evs = sink.snapshot();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SseEvent::RunFinished { run_id } if run_id.as_str() == "run-f3")),
        "跨节点取消后不应发 RunFinished（F-3：run 不得跑完）"
    );
    // 核心断言 2：durable 行 Cancelled 收口（非 Completed）
    let records = store
        .list(adk_core::run_store::RunFilter::default().queue(agent::ATTENDED_QUEUE))
        .await
        .unwrap_or_else(|e| panic!("durable list 失败：{} {}", e.code, e.message));
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].state,
        adk_core::run_store::RunState::Cancelled,
        "跨节点取消必须以 Cancelled 收口（旧缺陷：Completed 收口）"
    );
    // RUN_INTERRUPTED 行已落库（执行节点收尾）
    let rows = svc_a
        .deps()
        .transcript
        .read(session, 0, 1000)
        .await
        .unwrap_or_else(|e| panic!("transcript read 失败：{e}"));
    assert!(
        rows.iter().any(|r| r.kind == EventKind::RUN_INTERRUPTED),
        "跨节点取消必须落 RUN_INTERRUPTED 行"
    );
}

/// F-4 回归锁（D0/D1 前泵崩溃窗）：enqueue→claim→装配→pump 首拍间崩溃，用户行
/// 尚未落库——恢复面检测「入队起会话无 user 行」后从 durable 输入补发用户
/// turn：模型请求必须含该消息、transcript 必须落 user 行（旧缺陷：空 turn
/// 续跑 = 模型永远看不到消息，对空气作答）。
#[tokio::test]
async fn resume_resends_user_message_in_prepump_crash_window() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let recovery = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_secs(60),
    ));
    deps.attended_runs = None; // resume 走显式参数
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;

    // 崩溃形态：begin 落行认领后「死」——Runner 未启动，transcript 无 user 行
    let claimed = recovery
        .begin(tenant, owner, session, &run_input("run-f4", "帮我查天气"))
        .await
        .unwrap_or_else(|e| panic!("begin 失败：{e}"))
        .unwrap_or_else(|| panic!("空队列 begin 必须认领"));

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-f4",
        vec![vec![final_text("今天晴", None)]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    let input = agent::restore_run_input(&claimed.record)
        .ok_or_else(|| util::AppError::Internal("输入复原失败".into()))
        .unwrap_or_else(|e| panic!("输入复原失败：{e}"));
    assert!(
        input.messages.iter().any(|m| m.text == "帮我查天气"),
        "F-4：messages 必须从 durable 输入 JSON 复原（旧实现恒空）"
    );
    let enqueued_at = claimed.record.created_at;
    svc.resume_run(
        tenant, team, owner, session, &recovery, claimed, &input, &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("接管续跑失败：{e}"));
    llm::test_support::reset_default();

    // 核心断言 1：模型请求含补发的用户消息
    let recorded = mock.recorded();
    assert_eq!(recorded.len(), 1, "恢复续跑恰一次模型调用");
    let rendered = format!("{:?}", recorded[0]);
    assert!(
        rendered.contains("帮我查天气"),
        "模型请求必须含补发的用户消息（F-4 缺陷位：空 turn 对空气作答）"
    );
    // 核心断言 2：transcript 有 user 行（Runner 随补发 turn 落库）
    use adk_session::SessionService as _;
    let identity =
        agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("identity 失败：{e}"));
    let snap = svc
        .deps()
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("会话快照失败：{e}"));
    assert!(
        snap.events().all().iter().any(|ev| ev.author == "user"
            && ev.timestamp >= enqueued_at
            && format!("{:?}", ev.llm_response).contains("帮我查天气")),
        "transcript 必须落本 run 的 user 行（回放面恢复）"
    );
}

/// F-4 对照臂（D2 执行中接管）：Runner 已把用户行落库（timestamp ≥ 入队时刻）
/// ——恢复面不补发，空 turn 续跑，user 行数不变（防双发）。
#[tokio::test]
async fn resume_skips_user_resend_when_row_persisted() {
    let _mock_guard = MOCK_LOCK.lock().await;
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let store: Arc<dyn adk_core::DurableRunStore> =
        Arc::new(adk_core::run_store::InMemoryRunStore::new());
    let recovery = Arc::new(agent::AttendedDurable::without_backlog(
        store.clone(),
        "node-recovery",
        Duration::from_secs(60),
    ));
    deps.attended_runs = None;
    let svc = AgentService::new(deps);
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&svc.deps().db, tenant, owner).await;
    let _model = seed_default_model(&svc.deps().db, tenant, owner, team).await;
    create_session(&svc.deps().sessions, tenant, owner, session).await;

    let claimed = recovery
        .begin(
            tenant,
            owner,
            session,
            &run_input("run-f4b", "已在执行的消息"),
        )
        .await
        .unwrap_or_else(|e| panic!("begin 失败：{e}"))
        .unwrap_or_else(|| panic!("空队列 begin 必须认领"));
    // 模拟 Runner 已落用户行（D2 形态：执行中接管，事件形态同 Runner user turn）
    {
        use adk_session::SessionService as _;
        let mut ev = adk_core::Event::new(format!("inv-{}", uuid::Uuid::now_v7()));
        ev.author = "user".to_string();
        ev.llm_response.content = Some(Content::new("user").with_text("已在执行的消息"));
        svc.deps()
            .sessions
            .append_event(&session.to_string(), ev)
            .await
            .unwrap_or_else(|e| panic!("模拟 user 行落库失败：{e}"));
    }

    let mock = Arc::new(llm::test_support::MockLlm::new(
        "mock-f4b",
        vec![vec![final_text("续跑收尾", None)]],
    ));
    llm::test_support::install_default(mock.clone());
    let mut sink = SharedSink::default();
    let input = agent::restore_run_input(&claimed.record)
        .ok_or_else(|| util::AppError::Internal("输入复原失败".into()))
        .unwrap_or_else(|e| panic!("输入复原失败：{e}"));
    svc.resume_run(
        tenant, team, owner, session, &recovery, claimed, &input, &mut sink,
    )
    .await
    .unwrap_or_else(|e| panic!("接管续跑失败：{e}"));
    llm::test_support::reset_default();

    // 核心断言 1：模型请求不重复出现补发消息（历史中的原 user 行恰一次——
    // 空 turn 续跑，D2 语义不变；若补发则历史 + 新 turn 出现两次）
    let recorded = mock.recorded();
    assert_eq!(recorded.len(), 1);
    let rendered = format!("{:?}", recorded[0]);
    assert_eq!(
        rendered.matches("已在执行的消息").count(),
        1,
        "user 行已在库时不得补发（防双发污染模型上下文）"
    );
    // 核心断言 2：本消息的 user 行恰 1 条（模拟落库的那条——空 turn 的 Runner
    // 行无文本不计入；补发则出现第二条带文本行）
    use adk_session::SessionService as _;
    let identity =
        agent::identity_of(tenant, owner, session).unwrap_or_else(|e| panic!("identity 失败：{e}"));
    let snap = svc
        .deps()
        .sessions
        .get_for_identity(&identity)
        .await
        .unwrap_or_else(|e| panic!("会话快照失败：{e}"));
    let message_rows = snap
        .events()
        .all()
        .iter()
        .filter(|ev| {
            ev.author == "user" && format!("{:?}", ev.llm_response).contains("已在执行的消息")
        })
        .count();
    assert_eq!(message_rows, 1, "D2 接管不得重复落本消息 user 行");
}

/// F-5 回归锁：guard 执行期续租——TTL 过后 guard 仍被持有（互斥域本义恢复，
/// run 时长不受 guard TTL 硬上限、防双跑不再退化为 60s durable 心跳单保险）；
/// 停止续租后过期自愈路径不变（宕机/panic 残留语义保持）。
#[tokio::test]
async fn guard_renewal_extends_lease_beyond_ttl() {
    let mut deps = setup(tools::ToolRegistry::new(), None).await;
    let leases: Arc<dyn agent::SessionLease> = Arc::new(agent::StoreSessionLease::new(Arc::new(
        adk_core::InMemoryLeaseStore::new(),
    )));
    deps.leases = leases.clone();
    deps.lease_ttl = Duration::from_millis(200); // 续租周期 66ms
    let svc = AgentService::new(deps);
    let session = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let guard = leases
        .acquire(session, owner, Duration::from_millis(200))
        .await
        .unwrap_or_else(|e| panic!("guard 获取失败：{e}"))
        .unwrap_or_else(|| panic!("空库 guard 必须获取成功"));
    let generation = guard.generation;

    // 3×TTL 观测窗：无续租必已过期，有续租必须存活（互斥域本义）
    let mut renewal = svc.spawn_guard_renewal(session, owner, generation);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        leases.is_held(session).await,
        "执行期续租必须使 guard 存活超过 TTL（F-5 缺陷位：TTL 过后防双跑退化单保险）"
    );
    // 停止续租 → 按最后一次续租的 TTL 过期自愈（宕机/panic 残留语义保持）
    renewal.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !leases.is_held(session).await,
        "停止续租后 guard 必须按 TTL 过期自愈（panic 残留路径不得被续租续命）"
    );
    // guard 凭据未显式 release（过期收敛面——续租停止后由 TTL 收敛）
}

// ---------------------------------------------------------------------------
// QA ① 面锚测试（item 23 复用）：会话 thinkingLevel → 真实 HTTP /chat/completions
// 请求体可观测差异（合并原「会话 thinking 设置改变运行行为可观测」回归锁与 QA ②-1 验收）
// ---------------------------------------------------------------------------

struct LoopHttpCapture {
    base_url: String,
    bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    join: tokio::task::JoinHandle<()>,
}

impl Drop for LoopHttpCapture {
    fn drop(&mut self) {
        self.join.abort();
    }
}

async fn handle_openai_conn(
    sock: &mut tokio::net::TcpStream,
    bodies: &Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = match tokio::time::timeout(Duration::from_secs(15), sock.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let header_txt = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut content_len = 0usize;
    for line in header_txt.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().unwrap_or(0);
        }
    }
    let total = header_end + 4 + content_len;
    while buf.len() < total {
        let n = match tokio::time::timeout(Duration::from_secs(15), sock.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_val: serde_json::Value = match serde_json::from_slice(&buf[header_end + 4..total]) {
        Ok(v) => v,
        Err(_) => return,
    };
    let is_stream = body_val
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    bodies
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(body_val);
    let (ctype, resp_body) = if is_stream {
        (
            "text/event-stream",
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\ndata: [DONE]\n\n"
                .to_string(),
        )
    } else {
        (
            "application/json",
            serde_json::json!({
                "id": "c1", "object": "chat.completion", "created": 1700000000_i64,
                "model": "m",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
            })
            .to_string(),
        )
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(resp_body.as_bytes()).await;
    let _ = sock.flush().await;
}

async fn spawn_openai_capture() -> LoopHttpCapture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("回环监听 bind 失败: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let bg = bodies.clone();
    let join = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            handle_openai_conn(&mut sock, &bg).await;
        }
    });
    LoopHttpCapture {
        base_url: format!("http://{addr}"),
        bodies,
        join,
    }
}

/// QA ① 面锚测试（item 23 复用，测试名醒目锚定）：
/// 会话 `settings.thinkingLevel`（default/off/low/medium/high）改变 → 真实 `AgentService::run`
/// 走 `ProviderFactory` 构造的真 `adk-model` OpenAICompatible 客户端向回环 HTTP mock
/// 发出的 `/chat/completions` 请求体各档位真实差异；并追加非白名单主流 `glm-4.6` model_key
/// 验证框架 `takes_reasoning_effort` 闸不会吞掉下发值；再追加 `capabilities.thinking=false`
/// 的 `gpt-4o` 验证非思考型号任何档位不被塞 `reasoning_effort`（评审 ③b 返工面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_thinking_level_changes_llm_http_request_body() {
    use sea_orm::IntoActiveModel as _;
    let _lock = MOCK_LOCK.lock().await;
    llm::test_support::reset_default();
    let server = spawn_openai_capture().await;

    let deps = setup(tools::ToolRegistry::new(), None).await;
    let tenant = uuid::Uuid::now_v7();
    let owner = uuid::Uuid::now_v7();
    let session = uuid::Uuid::now_v7();
    let team = seed_tenant_and_user(&deps.db, tenant, owner).await;
    let model_id = seed_default_model(&deps.db, tenant, owner, team).await;
    create_session(&deps.sessions, tenant, owner, session).await;
    let db = deps.db.clone();

    // 把种子模型（model_id）所属供应商行的 base_url 指向回环 HTTP 录制器
    let mrow0 = db_entities::llm_models::Entity::find_by_id(model_id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 model: {e}"))
        .unwrap_or_else(|| panic!("seed model 行须在"));
    let prov_id = mrow0.provider_id;
    let prov_row = db_entities::llm_providers::Entity::find_by_id(prov_id)
        .one(db.conn())
        .await
        .unwrap_or_else(|e| panic!("查 provider: {e}"))
        .unwrap_or_else(|| panic!("provider 行须在"));
    let mut prov_am: db_entities::llm_providers::ActiveModel = prov_row.into_active_model();
    prov_am.base_url = Set(format!("{}/v1", server.base_url));
    prov_am
        .update(db.conn())
        .await
        .unwrap_or_else(|e| panic!("更新 provider base_url: {e}"));

    let set_model = |key: &str, thinking: bool| {
        let db = db.clone();
        let key = key.to_string();
        async move {
            let mrow = db_entities::llm_models::Entity::find_by_id(model_id)
                .one(db.conn())
                .await
                .unwrap_or_else(|e| panic!("查 model: {e}"))
                .unwrap_or_else(|| panic!("model 行须在"));
            let mut mam: db_entities::llm_models::ActiveModel = mrow.into_active_model();
            mam.model_key = Set(key);
            mam.capabilities = Set(Some(serde_json::json!({
                "context_window": 128_000u64,
                "thinking": thinking,
                "vision": false,
                "max_output": 4096u64,
            })));
            mam.update(db.conn())
                .await
                .unwrap_or_else(|e| panic!("更新 model_key/capabilities: {e}"));
        }
    };

    let svc = AgentService::new(deps);

    #[allow(clippy::too_many_arguments)]
    async fn run_level(
        svc: &AgentService,
        db: &db_core::Database,
        server: &LoopHttpCapture,
        tenant: uuid::Uuid,
        team: uuid::Uuid,
        owner: uuid::Uuid,
        session: uuid::Uuid,
        label: &str,
        settings: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let row = db_entities::sessions::Entity::find_by_id(session)
            .one(db.conn())
            .await
            .unwrap_or_else(|e| panic!("查 session: {e}"))
            .unwrap_or_else(|| panic!("业务 sessions 行须在"));
        let mut am: db_entities::sessions::ActiveModel = row.into();
        am.settings = Set(settings);
        am.update(db.conn())
            .await
            .unwrap_or_else(|e| panic!("更新 settings: {e}"));

        let before = server
            .bodies
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        let mut sink = SharedSink::default();
        let res = svc
            .run(
                tenant,
                team,
                owner,
                session,
                run_input(&format!("run-http-{label}-{}", before), "你好"),
                &mut sink,
            )
            .await;
        let all = server.bodies.lock().unwrap_or_else(|p| p.into_inner());
        let new_bodies = all[before..].to_vec();
        drop(all);
        assert!(
            res.is_ok(),
            "run {label} 必须成功（终态: {:?}）: {res:?}",
            sink.snapshot()
        );
        assert!(
            !new_bodies.is_empty(),
            "run {label} mock 必须抓到 HTTP 请求体"
        );
        // 每轮 run 首请求（主对话请求）body
        new_bodies[0].clone()
    }

    set_model("gpt-5-mock-qa234", true).await;
    let cases = [
        ("default", None, None),
        (
            "off",
            Some(serde_json::json!({"thinkingLevel": "off"})),
            Some("none"),
        ),
        (
            "low",
            Some(serde_json::json!({"thinkingLevel": "low"})),
            Some("low"),
        ),
        (
            "medium",
            Some(serde_json::json!({"thinkingLevel": "medium"})),
            Some("medium"),
        ),
        (
            "high",
            Some(serde_json::json!({"thinkingLevel": "high"})),
            Some("high"),
        ),
    ];
    let mut bodies_seen = Vec::new();
    for (label, settings, expected_re) in cases {
        let body = run_level(
            &svc, &db, &server, tenant, team, owner, session, label, settings,
        )
        .await;
        assert_eq!(body["model"], serde_json::json!("gpt-5-mock-qa234"));
        assert_eq!(
            body.get("reasoning_effort").cloned(),
            expected_re.map(|s| serde_json::json!(s)),
            "模型 gpt-5-mock-qa234 档位 {label} 的 HTTP reasoning_effort 不符: {body}"
        );
        assert!(
            body.get("thinking").is_none(),
            "OpenAI body 不应混入 Anthropic thinking"
        );
        bodies_seen.push((label, body));
    }
    for i in 0..bodies_seen.len() {
        for j in (i + 1)..bodies_seen.len() {
            let mut a = bodies_seen[i].1.clone();
            let mut b = bodies_seen[j].1.clone();
            if let Some(o) = a.as_object_mut() {
                o.remove("messages");
            }
            if let Some(o) = b.as_object_mut() {
                o.remove("messages");
            }
            assert_ne!(
                a, b,
                "档位 {} 与 {} 的 /chat/completions 非消息请求体必须存在差异",
                bodies_seen[i].0, bodies_seen[j].0
            );
        }
    }

    // 非白名单模型名 glm-4.6（不在 adk-model takes_reasoning_effort 白名单内）：
    // client 预置 configured effort 打开 `configured.is_some()` 闸 → low/high 仍真实下发，
    // default 仍不带参。
    set_model("glm-4.6", true).await;
    for (label, settings, expected_re) in [
        (
            "glm-low",
            Some(serde_json::json!({"thinkingLevel": "low"})),
            Some("low"),
        ),
        (
            "glm-high",
            Some(serde_json::json!({"thinkingLevel": "high"})),
            Some("high"),
        ),
        ("glm-default", None, None),
    ] {
        let body = run_level(
            &svc, &db, &server, tenant, team, owner, session, label, settings,
        )
        .await;
        assert_eq!(body["model"], serde_json::json!("glm-4.6"));
        assert_eq!(
            body.get("reasoning_effort").cloned(),
            expected_re.map(|s| serde_json::json!(s)),
            "白名单外 glm-4.6 档位 {label} 的 HTTP reasoning_effort 应穿透框架闸: {body}"
        );
    }

    // 评审 ③b 次级：capabilities.thinking=false 的非思考型号（gpt-4o）任何档位
    // （含 off/low/medium/high）都不得下发 reasoning_effort/thinking；Default 保持干净不带参。
    set_model("gpt-4o", false).await;
    for (label, settings) in [
        (
            "gpt4o-off",
            Some(serde_json::json!({"thinkingLevel": "off"})),
        ),
        (
            "gpt4o-low",
            Some(serde_json::json!({"thinkingLevel": "low"})),
        ),
        (
            "gpt4o-medium",
            Some(serde_json::json!({"thinkingLevel": "medium"})),
        ),
        (
            "gpt4o-high",
            Some(serde_json::json!({"thinkingLevel": "high"})),
        ),
        ("gpt4o-default", None),
    ] {
        let body = run_level(
            &svc, &db, &server, tenant, team, owner, session, label, settings,
        )
        .await;
        assert_eq!(body["model"], serde_json::json!("gpt-4o"));
        assert!(
            body.get("reasoning_effort").is_none() && body.get("thinking").is_none(),
            "gpt-4o(thinking:false) 档位 {label} 不得下发 reasoning_effort/thinking: {body}"
        );
    }
}
