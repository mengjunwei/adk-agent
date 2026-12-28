//! 评审返工（B1/B2/M1/L1/L3）真链测试模块（详见各测试函数注释）。
//!
//! - B1：生产 goal RunConfig（handler=None）Ask 挂卡与真 GoalWorker park/wake/resume 测试
//! - B2：真 Runner + 真 OpenAI HTTP mock 抓包验证拒绝原因回模型与不可重试拒绝语义
//! - M1/L3：敏感 key 名脱敏全展示面覆盖与宽面 inbox 2KB 截断、Approve 恢复实收原参
//! - L1：短 shell 前缀规则不误命中非 shell 命名空间主体

#![allow(clippy::too_many_lines)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{
    Content, DurableRunStore, ErrorCategory, Event, Part, ReadonlyContext, RunCheckpointRef,
    RunConfig, RunState, SessionId, StreamingMode, Tool, ToolConfirmationRequest, ToolContext,
    ToolResultStatus, Toolset, UserId,
};
use adk_session::SessionService as _;
use sea_orm::{ActiveModelTrait as _, ColumnTrait, EntityTrait as _, QueryFilter as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tools::ApprovalStore as _;
use tools::gating::{GatedTool, GatedToolset, GatingDomain, PREVIEW_MAX_CHARS};
use uuid::Uuid;

use super::ApprovalFilterToolset;

// ---------------------------------------------------------------------------
// 通用测试夹具
// ---------------------------------------------------------------------------

struct ChainCtx {
    tenant_s: String,
    user_s: String,
    session_s: String,
    call_id: String,
    actions: Mutex<adk_core::EventActions>,
    run_config: RunConfig,
    content: Content,
}

impl ChainCtx {
    fn new(
        tenant: Uuid,
        user: Uuid,
        session: Uuid,
        call_id: &str,
        run_config: RunConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            tenant_s: tenant.to_string(),
            user_s: user.to_string(),
            session_s: session.to_string(),
            call_id: call_id.to_string(),
            actions: Mutex::new(adk_core::EventActions::default()),
            run_config,
            content: Content::new("user").with_text("test"),
        })
    }

    fn held(&self) -> Option<ToolConfirmationRequest> {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tool_confirmation
            .clone()
    }

    fn readonly(self: &Arc<Self>) -> Arc<dyn ReadonlyContext> {
        self.clone()
    }
}

#[async_trait::async_trait]
impl ReadonlyContext for ChainCtx {
    fn invocation_id(&self) -> &str {
        "inv-chain"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        &self.user_s
    }
    fn app_name(&self) -> &str {
        &self.tenant_s
    }
    fn session_id(&self) -> &str {
        &self.session_s
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
    fn acting_context(&self) -> adk_core::ActingContext {
        adk_core::ActingContext::new(
            adk_core::AgentPrincipal::derived(self.app_name(), self.agent_name())
                .with_tenant(self.app_name()),
        )
        .on_behalf_of(adk_core::SubjectRef::new(
            adk_core::SubjectKind::Human,
            self.user_id(),
        ))
    }
}

#[async_trait::async_trait]
impl adk_core::CallbackContext for ChainCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for ChainCtx {
    fn function_call_id(&self) -> &str {
        &self.call_id
    }
    fn actions(&self) -> adk_core::EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_actions(&self, actions: adk_core::EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = actions;
    }
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(Vec::new())
    }
    fn run_config(&self) -> Option<&RunConfig> {
        Some(&self.run_config)
    }
}

/// 记录实收参数的桩工具（验证 R1：Approve 后内层拿到原始未脱敏 args）。
struct RecordingTool {
    tool_name: String,
    seen: Arc<Mutex<Vec<Value>>>,
    fired: Arc<AtomicUsize>,
}

impl RecordingTool {
    fn new(tool_name: &str) -> (Arc<Self>, Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fired = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                tool_name: tool_name.to_string(),
                seen: seen.clone(),
                fired: fired.clone(),
            }),
            seen,
            fired,
        )
    }
}

#[async_trait::async_trait]
impl Tool for RecordingTool {
    fn name(&self) -> &str {
        &self.tool_name
    }
    fn description(&self) -> &str {
        "recording stub tool"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        self.fired.fetch_add(1, Ordering::SeqCst);
        self.seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(args);
        Ok(json!({ "ok": true, "tool": self.tool_name }))
    }
}

struct StubToolset {
    items: Vec<Arc<dyn Tool>>,
}

#[async_trait::async_trait]
impl Toolset for StubToolset {
    fn name(&self) -> &str {
        "stub-toolset"
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        Ok(self.items.clone())
    }
}

async fn migrated_gate_with_service() -> (Arc<approval::ApprovalGateImpl>, db_core::Database) {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("SQLite 失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
    gate.init_approval_service(None)
        .unwrap_or_else(|e| panic!("init_approval_service 失败: {e}"));
    (gate, db)
}

async fn insert_shell_rule(db: &db_core::Database, tenant: Uuid, pattern: &str, action: i16) {
    db_entities::shell_rules::ActiveModel {
        id: sea_orm::Set(Uuid::now_v7()),
        tenant_id: sea_orm::Set(tenant),
        priority: sea_orm::Set(1),
        pattern: sea_orm::Set(pattern.to_string()),
        action: sea_orm::Set(action),
        team_id: sea_orm::Set(None),
        enabled: sea_orm::Set(true),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 shell_rules 失败: {e}"));
}

async fn set_session_policy(db: &db_core::Database, session: Uuid, policy: &str) {
    db_entities::sessions::Entity::update_many()
        .col_expr(
            db_entities::sessions::Column::Settings,
            sea_orm::sea_query::Expr::value(json!({ "approvalPolicy": policy })),
        )
        .filter(db_entities::sessions::Column::Id.eq(session))
        .exec(db.conn())
        .await
        .unwrap_or_else(|e| panic!("改 session settings 失败: {e}"));
}

async fn seed_simple_session(db: &db_core::Database, tenant: Uuid, owner: Uuid, session: Uuid) {
    use sea_orm::ConnectionTrait as _;
    let now = chrono::Utc::now();
    let now_s = now.to_rfc3339();
    let team = Uuid::now_v7();
    let project = Uuid::now_v7();
    let provider = Uuid::now_v7();
    let _ = db_entities::tenants::ActiveModel {
        id: sea_orm::Set(tenant),
        created_by: sea_orm::Set(None),
        name: sea_orm::Set(format!("t-{tenant}")),
        brand_ref: sea_orm::Set(None),
        created_at: sea_orm::Set(now),
        status: sea_orm::Set(1),
    }
    .insert(db.conn())
    .await;
    let _ = db_entities::teams::ActiveModel {
        id: sea_orm::Set(team),
        tenant_id: sea_orm::Set(tenant),
        name: sea_orm::Set("tm".into()),
        created_by: sea_orm::Set(owner),
        created_at: sea_orm::Set(now),
        archived_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await;
    let _ = db_entities::users::ActiveModel {
        id: sea_orm::Set(owner),
        username: sea_orm::Set(Some(format!("u-{}", owner.simple()))),
        password_hash: sea_orm::Set("x".into()),
        display_name: sea_orm::Set("u".into()),
        is_platform_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(now),
        disabled_at: sea_orm::Set(None),
    }
    .insert(db.conn())
    .await;
    db.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, created_at, updated_at) VALUES (?, ?, ?, 'p', NULL, ?, ?, ?)",
            vec![
                sea_orm::Value::Uuid(Some(project)),
                sea_orm::Value::Uuid(Some(tenant)),
                sea_orm::Value::Uuid(Some(team)),
                sea_orm::Value::Uuid(Some(owner)),
                sea_orm::Value::String(Some(now_s.clone())),
                sea_orm::Value::String(Some(now_s)),
            ],
        ))
        .await
        .unwrap_or_else(|e| panic!("projects 失败: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: sea_orm::Set(provider),
        tenant_id: sea_orm::Set(tenant),
        team_id: sea_orm::Set(team),
        name: sea_orm::Set("prov".into()),
        protocol: sea_orm::Set(1),
        base_url: sea_orm::Set("https://example.invalid/v1".into()),
        api_key_enc: sea_orm::Set(None),
        key_suffix: sea_orm::Set(None),
        enabled: sea_orm::Set(true),
        owner_user_id: sea_orm::Set(owner),
        visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("provider 失败: {e}"));
    db_entities::sessions::ActiveModel {
        id: sea_orm::Set(session),
        tenant_id: sea_orm::Set(tenant),
        owner_user_id: sea_orm::Set(owner),
        title: sea_orm::Set(Some("s".into())),
        model_id: sea_orm::Set(None),
        settings: sea_orm::Set(Some(json!({ "approvalPolicy": "ask_when_needed" }))),
        source: sea_orm::Set(1),
        fork_session_id: sea_orm::Set(None),
        fork_ordinal: sea_orm::Set(None),
        last_active_at: sea_orm::Set(now),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
        team_id: sea_orm::Set(team),
        visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: sea_orm::Set(project),
        provider_id: sea_orm::Set(provider),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("session 失败: {e}"));
}

/// 生产 REST approve/reject 主路径同序（http-api/src/routes/run.rs:721-731）。
async fn production_decide(
    gate: &approval::ApprovalGateImpl,
    call_id: &str,
    approve: bool,
    reason: &str,
) {
    let native_action = if approve {
        approval::NativeAction::Approve
    } else {
        approval::NativeAction::Reject {
            reason: reason.to_string(),
        }
    };
    let res = gate
        .decide_native(call_id, native_action)
        .await
        .unwrap_or_else(|e| panic!("decide_native 失败: {e}"));
    assert!(
        res.is_some(),
        "decide_native 应命中原生收件箱 open 请求（call_id={call_id}）"
    );
    let narrow = if approve {
        tools::ApprovalDecision::Approve { answer: None }
    } else {
        tools::ApprovalDecision::Deny {
            reason: reason.to_string(),
        }
    };
    let wrote = gate
        .decide_by_call(call_id, narrow)
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败: {e}"));
    assert!(wrote, "窄联动 decide_by_call 应写回决定");
}

async fn drain_events(stream: adk_core::EventStream) -> Vec<Event> {
    use futures::StreamExt as _;
    let mut stream = stream;
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(ev) => out.push(ev),
            Err(e) => panic!("事件流错误: {} {}", e.code, e.message),
        }
    }
    out
}

async fn wait_until<F, Fut>(what: &str, timeout: Duration, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if f().await {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待超时（{}ms）：{what}",
            timeout.as_millis()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn mk_inmemory_sessions() -> Arc<adk_session::InMemorySessionService> {
    Arc::new(adk_session::InMemorySessionService::new())
}

async fn create_mem_session(
    sessions: &adk_session::InMemorySessionService,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
) {
    sessions
        .create(adk_session::CreateRequest {
            app_name: tenant.to_string(),
            user_id: owner.to_string(),
            session_id: Some(session.to_string()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("InMemory session create: {e}"));
}

// ---------------------------------------------------------------------------
// B1-1：真实 goal worker RunConfig（handler=None）下 G1/G2/G3 Ask 全挂卡；attended
// handler=None 对照同样挂卡。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn b1_goal_runconfig_handler_none_holds_g1_g2_g3_and_attended_control() {
    let (gate, db) = migrated_gate_with_service().await;
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    seed_simple_session(&db, tenant, owner, session).await;
    // 与 goal/src/worker.rs:747-779 完全同构的生产 RunConfig：只 durable_run_id +
    // approval_service（绝不注入任何测试 tool_confirmation_handler）。
    let run_config = RunConfig::builder()
        .durable_run_id("run-b1-goal-direct")
        .approval_service(
            gate.approval_service()
                .unwrap_or_else(|| panic!("service 应装配")),
        )
        .build();
    assert!(
        run_config.tool_confirmation_handler.is_none(),
        "前置铁证：生产 goal RunConfig tool_confirmation_handler 必须为 None"
    );

    for policy in ["ask_when_needed", "always_confirm"] {
        set_session_policy(&db, session, policy).await;
        let (mcp_inner, _, mcp_fired) = RecordingTool::new("mcp__srv__op");
        let mcp_ts = GatedToolset::mcp(
            Arc::new(StubToolset {
                items: vec![mcp_inner],
            }),
            gate.clone(),
        );
        let mcp_tool = mcp_ts
            .tools(ChainCtx::new(tenant, owner, session, "e0", run_config.clone()).readonly())
            .await
            .unwrap_or_else(|e| panic!("tools: {e}"))
            .pop()
            .unwrap_or_else(|| panic!("mcp tool"));

        // G2：经生产 attended 同一包装源 wrap_tools(Subagent) 包框架真实 start_subagent
        let raw_sub = adk_agent::subagents::SubagentTools::new(Arc::new(NoopSubHost))
            .tools()
            .into_iter()
            .find(|t| t.name() == "start_subagent")
            .unwrap_or_else(|| panic!("start_subagent 应在"));
        let sub_tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
            raw_sub,
            gate.clone(),
            GatingDomain::Subagent,
        ));

        let (wf_inner, _, wf_fired) = RecordingTool::new("write_file");
        let mut reg = tools::ToolRegistry::new();
        reg.register(wf_inner);
        let af = ApprovalFilterToolset {
            name: "builtin",
            inner: Arc::new(reg),
            gate: gate.clone(),
        };
        let wf_tool = af
            .tools(ChainCtx::new(tenant, owner, session, "e0", run_config.clone()).readonly())
            .await
            .unwrap_or_else(|e| panic!("builtin tools: {e}"))
            .pop()
            .unwrap_or_else(|| panic!("write_file 应在"));

        let cases: Vec<(&str, Arc<dyn Tool>, Value)> = vec![
            ("G1-MCP", mcp_tool, json!({ "x": 1 })),
            ("G2-subagent", sub_tool, json!({ "task": "write code" })),
            (
                "G3-write_file",
                wf_tool,
                json!({ "path": "a.txt", "content": "b" }),
            ),
        ];
        for (idx, (tag, tool, args)) in cases.into_iter().enumerate() {
            let cid = format!("b1-{policy}-{idx}");
            let ctx = ChainCtx::new(tenant, owner, session, &cid, run_config.clone());
            let out = tool.execute(ctx.clone(), args).await.unwrap_or_else(|e| {
                panic!("{policy} {tag} 在 handler=None 下不应报工具错误，应挂卡: {e}")
            });
            assert!(
                adk_core::is_confirmation_pending(&out),
                "{policy} {tag} 应返回 confirmation_pending，实际 {out}"
            );
            assert!(
                ctx.held().is_some(),
                "{policy} {tag} 应写 ctx actions.tool_confirmation（goal 挂起唯一信号）"
            );
        }
        assert_eq!(mcp_fired.load(Ordering::SeqCst), 0);
        assert_eq!(wf_fired.load(Ordering::SeqCst), 0);
    }

    let pending = gate
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending: {e}"));
    assert_eq!(
        pending.len(),
        6,
        "两档各 3 域应共登记 6 条窄 pending 等待项"
    );

    // attended handler=None 对照（纯默认 RunConfig，handler/store/service 全 None）：
    let (at, au, asid) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let attended_default_rc = RunConfig::default();
    assert!(attended_default_rc.tool_confirmation_handler.is_none());
    let (inner, _, fired_att) = RecordingTool::new("mcp__srv__att");
    let t_att = GatedTool::new(inner, gate.clone(), GatingDomain::Mcp);
    let ctx_att = ChainCtx::new(at, au, asid, "att-h-none", attended_default_rc);
    let out_att = t_att
        .execute(ctx_att.clone(), json!({ "k": 1 }))
        .await
        .unwrap_or_else(|e| panic!("attended handler=None 对照也应挂卡而非 Err: {e}"));
    assert!(adk_core::is_confirmation_pending(&out_att));
    assert!(ctx_att.held().is_some());
    assert_eq!(fired_att.load(Ordering::SeqCst), 0);
}

/// 审批 deny code 错误桩（镜像 server-core 包装器口径：`ErrorComponent::Tool` +
/// `ErrorCategory::Unavailable` + 历史 deny code + operator reason 文案）——
/// item 110 低项 3 真链机制锁：reason 只经 agent 级审批回调回灌。
struct DenyErrTool;

#[async_trait::async_trait]
impl Tool for DenyErrTool {
    fn name(&self) -> &str {
        "shell"
    }
    fn description(&self) -> &str {
        "deny stub"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            ErrorCategory::Unavailable,
            "tool.shell.denied",
            "Shell command denied by operator: reviewer declined secret call".to_string(),
        ))
    }
}

struct NoopSubHost;
#[async_trait::async_trait]
impl adk_core::SubagentHost for NoopSubHost {
    async fn start(
        &self,
        _: adk_core::SubagentStart,
    ) -> adk_core::Result<adk_core::SubagentRecord> {
        Err(test_err("host start must not be reached before approval"))
    }
    async fn get(
        &self,
        _: &adk_core::SubagentScope,
        _: &str,
    ) -> adk_core::Result<Option<adk_core::SubagentRecord>> {
        Err(test_err("unused"))
    }
    async fn list(
        &self,
        _: &adk_core::SubagentScope,
    ) -> adk_core::Result<Vec<adk_core::SubagentRecord>> {
        Err(test_err("unused"))
    }
    async fn send(
        &self,
        _: &adk_core::SubagentScope,
        _: &str,
        _: &str,
    ) -> adk_core::Result<adk_core::FollowUp> {
        Err(test_err("unused"))
    }
    async fn cancel(
        &self,
        _: &adk_core::SubagentScope,
        _: &str,
    ) -> adk_core::Result<adk_core::SubagentRecord> {
        Err(test_err("unused"))
    }
}

fn test_err(msg: &str) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "test.spy_host",
        msg.to_string(),
    )
}

// ---------------------------------------------------------------------------
// B1-2/3：真 GoalWorker 循环 + 真 SqliteRunStore + 真 Runner + goal RunConfig：
// Ask → Waiting + AwaitingApproval parked → 生产 decide → wake → resume 真行为。
// ---------------------------------------------------------------------------

struct NullOutcome;

#[async_trait::async_trait]
impl goal::worker::RunOutcomeSink for NullOutcome {
    async fn on_started(&self, _: &goal::worker::RunContext) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_usage(&self, _: &goal::worker::RunContext, _: i64) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_progress(&self, _: &goal::worker::RunContext, _: bool) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_approval_held(
        &self,
        _: &goal::worker::RunContext,
        _: Vec<String>,
    ) -> util::AppResult<()> {
        Ok(())
    }
    async fn on_finished(
        &self,
        _: &goal::worker::RunContext,
        _: &goal::worker::RunEnd,
        _: i64,
    ) -> util::AppResult<()> {
        Ok(())
    }
}

struct GoalRig {
    gate: Arc<approval::ApprovalGateImpl>,
    runs: Arc<adk_session::SqliteRunStore>,
    tenant: Uuid,
    run_id: String,
    fired: Arc<AtomicUsize>,
    llm: Arc<adk_model::ScriptedLlm>,
    shutdown: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

impl GoalRig {
    async fn close(self) {
        self.shutdown.cancel();
        self.join.abort();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.join).await;
    }
}

async fn start_goal_rig(responses: Vec<adk_model::ScriptedResponse>) -> GoalRig {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("db: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("migrate: {e}"));
    let run_file = std::env::temp_dir().join(format!("b1-runs-{}.db", Uuid::now_v7().simple()));
    let url = format!(
        "sqlite://{}?mode=rwc",
        run_file.to_string_lossy().replace('\\', "/")
    );
    let runs = Arc::new(
        adk_session::SqliteRunStore::new(&url)
            .await
            .unwrap_or_else(|e| panic!("SqliteRunStore: {e}")),
    );
    runs.migrate()
        .await
        .unwrap_or_else(|e| panic!("run store migrate: {e}"));

    let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
    gate.init_approval_service(Some(runs.clone() as Arc<dyn DurableRunStore>))
        .unwrap_or_else(|e| panic!("init_approval_service(runs): {e}"));

    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    let llm = Arc::new(adk_model::ScriptedLlm::new("b1-scripted", responses));
    let (inner_tool, _, fired) = RecordingTool::new("write_file");

    let mut reg = tools::ToolRegistry::new();
    reg.register(inner_tool);
    let toolset: Arc<dyn Toolset> = Arc::new(ApprovalFilterToolset {
        name: "builtin",
        inner: Arc::new(reg),
        gate: gate.clone(),
    });

    let model: Arc<dyn adk_core::Llm> = llm.clone();
    let agent = adk_agent::LlmAgentBuilder::new("root")
        .model(model)
        .instruction("test goal agent")
        .toolset(toolset)
        .on_tool_error(agent::hooks::approval_tool_error_callback())
        .build()
        .unwrap_or_else(|e| panic!("LlmAgent 构造失败: {} {}", e.code, e.message));
    let agent: Arc<dyn adk_core::Agent> = Arc::new(agent);

    // 与 TeamRunnerProvider 同构的 runner 基线（invocation_hooks = PlatformHooks，
    // tool_confirmation_handler = None）；worker 每轮用 worker.rs:747-779 自建 RunConfig 覆盖。
    let base_rc = RunConfig {
        invocation_hooks: vec![Arc::new(agent::PlatformHooks::new())],
        ..RunConfig::default()
    };
    let sessions: Arc<dyn adk_session::SessionService> = mk_inmemory_sessions().await;
    let runs_dyn: Arc<dyn DurableRunStore> = runs.clone();
    let ledger: Arc<dyn adk_core::ActionLedger> = Arc::new(adk_core::InMemoryActionLedger::new());
    let approval_store: Arc<dyn adk_core::ApprovalStore> = gate.clone();

    let runs_p = runs_dyn.clone();
    let sessions_p = sessions.clone();
    let provider = Arc::new(goal::worker::FactoryRunnerProvider(move || {
        adk_runner::Runner::builder()
            .app_name(tenant.to_string())
            .agent(agent.clone())
            .session_service(sessions_p.clone())
            .run_config(base_rc.clone())
            .durable_run_store(runs_p.clone())
            .approval_store(approval_store.clone())
            .action_ledger(ledger.clone())
            .build()
            .map_err(|e| util::AppError::Internal(format!("Runner 构造失败: {e}")))
    }));

    let queue = format!("goal-b1-{}", Uuid::now_v7().simple());
    let cfg = goal::worker::GoalWorkerConfig {
        queue: queue.clone(),
        worker_id: format!("w-{}", Uuid::now_v7().simple()),
        lease_ttl: Duration::from_secs(10),
        poll_interval: Duration::from_millis(20),
        heartbeat_interval: Duration::from_millis(200),
        max_attempts: 3,
        empty_run_blocked_threshold: 3,
        run_budget: config::GoalRunBudget::default(),
        target: "root".into(),
        wait_until_secs: None, // pause 档（无时限等人工 decide+wake）
        activity_hook: None,
        event_forwarder: None,
        approval_service: gate.approval_service(),
        audit: None,
        verify_every_rounds: 0,
    };
    let worker = goal::worker::GoalWorker::new(
        runs_dyn.clone(),
        sessions,
        provider as Arc<dyn goal::RunnerProvider>,
        Arc::new(NullOutcome),
        cfg,
    )
    .unwrap_or_else(|e| panic!("GoalWorker 构造失败: {e}"));
    let shutdown = CancellationToken::new();
    let sd = shutdown.clone();
    let join = tokio::spawn(async move {
        let _ = worker.run_loop(sd).await;
    });

    let new_run = adk_core::NewRun::new(
        queue,
        tenant.to_string(),
        owner.to_string(),
        "root",
        json!({ "text": "write the file" }),
    )
    .with_session_id(session.to_string());
    let enq = runs_dyn
        .enqueue(new_run)
        .await
        .unwrap_or_else(|e| panic!("enqueue run 失败: {} {}", e.code, e.message));
    let run_id = match enq {
        adk_core::Enqueued::Created(r) | adk_core::Enqueued::Existing(r) => r.run_id,
        other => panic!("预期 Created run，实际 {other:?}"),
    };

    GoalRig {
        gate,
        runs,
        tenant,
        run_id,
        fired,
        llm,
        shutdown,
        join,
    }
}

async fn parked_checkpoint(runs: &adk_session::SqliteRunStore, run_id: &str) -> bool {
    match runs.get(run_id).await {
        Ok(Some(r)) => {
            r.state == RunState::Waiting
                && matches!(
                    r.checkpoint,
                    Some(RunCheckpointRef::AwaitingApproval { .. })
                )
        }
        _ => false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_real_goal_worker_approve_parks_then_wakes_and_executes_once() {
    let path = format!("b1-approve-{}.txt", Uuid::now_v7().simple());
    let rig = start_goal_rig(vec![
        adk_model::ScriptedResponse::function_call(
            "write_file",
            json!({ "path": path, "content": "original-body" }),
        ),
        adk_model::ScriptedResponse::text("goal write done after approval"),
    ])
    .await;
    let runs_dyn: Arc<dyn DurableRunStore> = rig.runs.clone();
    let run_id = rig.run_id.clone();

    wait_until(
        "goal worker 挂起停靠（Waiting + AwaitingApproval）",
        Duration::from_secs(15),
        || parked_checkpoint(&rig.runs, &run_id),
    )
    .await;

    let rec = rig
        .runs
        .get(&run_id)
        .await
        .unwrap_or_else(|e| panic!("get run: {e}"))
        .unwrap_or_else(|| panic!("run 应存在"));
    match &rec.checkpoint {
        Some(RunCheckpointRef::AwaitingApproval {
            fingerprints,
            expires_at,
            ..
        }) => {
            assert!(!fingerprints.is_empty());
            assert_eq!(
                *expires_at, None,
                "pause 档 AwaitingApproval expires_at 应为 None"
            );
        }
        other => panic!("应为 AwaitingApproval checkpoint，实际 {other:?}"),
    }
    assert_eq!(
        rig.fired.load(Ordering::SeqCst),
        0,
        "挂起停靠阶段内层不得执行"
    );

    let pendings = rig
        .gate
        .list_pending(rig.tenant, None)
        .await
        .unwrap_or_else(|e| panic!("list_pending: {e}"));
    assert_eq!(pendings.len(), 1, "窄等待表应恰一条挂卡记录");
    let call_id = pendings[0].function_call_id.clone();

    production_decide(&rig.gate, &call_id, true, "").await;
    let _ = runs_dyn.wake(&run_id).await;

    wait_until("恢复后 run Completed", Duration::from_secs(15), || {
        let r = runs_dyn.clone();
        let id = run_id.clone();
        async move {
            r.get(&id)
                .await
                .ok()
                .flatten()
                .is_some_and(|rec| rec.state == RunState::Completed)
        }
    })
    .await;
    assert_eq!(
        rig.fired.load(Ordering::SeqCst),
        1,
        "Approve 恢复后 write_file 应恰好真执行一次"
    );
    assert_eq!(rig.llm.requests().len(), 2, "首轮 + 恢复轮共两次模型调用");
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_real_goal_worker_deny_parks_then_wakes_and_does_not_execute() {
    let path = format!("b1-deny-{}.txt", Uuid::now_v7().simple());
    let rig = start_goal_rig(vec![
        adk_model::ScriptedResponse::function_call(
            "write_file",
            json!({ "path": path, "content": "should-not-be-written" }),
        ),
        adk_model::ScriptedResponse::text("goal finished after denial"),
    ])
    .await;
    let runs_dyn: Arc<dyn DurableRunStore> = rig.runs.clone();
    let run_id = rig.run_id.clone();

    wait_until(
        "goal worker 挂起停靠（Waiting + AwaitingApproval）",
        Duration::from_secs(15),
        || parked_checkpoint(&rig.runs, &run_id),
    )
    .await;
    assert_eq!(rig.fired.load(Ordering::SeqCst), 0);

    let pendings = rig
        .gate
        .list_pending(rig.tenant, None)
        .await
        .unwrap_or_else(|e| panic!("list_pending: {e}"));
    let call_id = pendings[0].function_call_id.clone();
    production_decide(&rig.gate, &call_id, false, "operator rejected goal write").await;
    let _ = runs_dyn.wake(&run_id).await;

    wait_until(
        "拒绝后恢复轮应正常完成",
        Duration::from_secs(15),
        || {
            let r = runs_dyn.clone();
            let id = run_id.clone();
            async move {
                r.get(&id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|rec| rec.state == RunState::Completed)
            }
        },
    )
    .await;
    assert_eq!(
        rig.fired.load(Ordering::SeqCst),
        0,
        "Deny 恢复后内层 write_file 不得执行"
    );
    let reqs = rig.llm.requests();
    assert!(reqs.len() >= 2, "应有首轮 + 恢复轮模型请求");
    let body = serde_json::to_string(&reqs[1].contents).unwrap_or_default();
    assert!(
        body.contains("operator rejected goal write"),
        "goal 恢复轮模型应收到操作人拒绝原因，实际请求尾部: {body}"
    );
    rig.close().await;
}

// ---------------------------------------------------------------------------
// B2：真 Runner + 真 OpenAI HTTP 客户端向回环 HTTP mock 抓包：
// 挂卡 → 原生 Reject(reason="reviewer declined secret call") → resume → 下一次
// HTTP 请求 FunctionResponse 含拒绝原因且 is_error/拒绝语义正确（should_retry=false）。
// ---------------------------------------------------------------------------

struct HttpCapture {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    join: tokio::task::JoinHandle<()>,
}

impl HttpCapture {
    fn bodies_snapshot(&self) -> Vec<Value> {
        self.bodies
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn stop(&self) {
        self.join.abort();
    }
}

async fn spawn_openai_http_capture(scripted: Vec<Value>) -> HttpCapture {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind 回环失败: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("local_addr: {e}"));
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(VecDeque::from(scripted)));
    let bodies_bg = bodies.clone();
    let join = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let bodies_c = bodies_bg.clone();
            let queue_c = queue.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 2048];
                let header_end = loop {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                    if buf.len() > 256 * 1024 {
                        return;
                    }
                };
                let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
                let mut len = 0usize;
                for line in headers.lines() {
                    if let Some(v) = line.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let total = header_end + 4 + len;
                while buf.len() < total {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                let Ok(body_val) = serde_json::from_slice::<Value>(&buf[header_end + 4..total])
                else {
                    return;
                };
                bodies_c
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(body_val);
                let resp_json = queue_c
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pop_front()
                    .unwrap_or_else(|| {
                        json!({
                            "id": "c-x", "object": "chat.completion", "created": 1700000000_i64,
                            "model": "m",
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": "extra"}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                        })
                    });
                let payload = resp_json.to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(payload.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });
    HttpCapture {
        base_url: format!("http://{addr}"),
        bodies,
        join,
    }
}

fn tool_call_http_body(tool_name: &str, args: &str) -> Value {
    json!({
        "id": "chatcmpl-g1", "object": "chat.completion", "created": 1700000000_i64,
        "model": "m",
        "choices": [{"index": 0, "message": {
            "role": "assistant", "content": null,
            "tool_calls": [{"id": "call-b2-fixed", "type": "function", "function": {"name": tool_name, "arguments": args}}]
        }, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 5, "total_tokens": 10}
    })
}

fn text_http_body(text: &str) -> Value {
    json!({
        "id": "chatcmpl-g2", "object": "chat.completion", "created": 1700000000_i64,
        "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
    })
}

/// 从 HTTP 请求 JSON 里抽出首个 role="tool" 消息的 content 文本。
fn tool_message_content(http_body: &Value) -> String {
    http_body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|m| {
                if m.get("role").and_then(Value::as_str) == Some("tool") {
                    m.get("content").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| panic!("HTTP 请求体应含 role=tool 消息: {http_body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_operator_reject_function_response_reason_and_no_retry_http_capture() {
    const REASON: &str = "reviewer declined secret call";
    let (gate, _db) = migrated_gate_with_service().await;
    let service = gate
        .approval_service()
        .unwrap_or_else(|| panic!("service 装配"));

    // 三组合：双挂（attended 标准）/ 仅 PlatformHooks / 仅 approval_tool_error_callback（goal 形态）
    let combos = [(true, true), (true, false), (false, true)];
    let mut scripted_http = Vec::new();
    for _ in 0..combos.len() {
        scripted_http.push(tool_call_http_body(
            "start_subagent",
            "{\"task\":\"deploy\"}",
        ));
        scripted_http.push(text_http_body("acknowledged rejection, will not retry"));
    }
    let http = spawn_openai_http_capture(scripted_http).await;
    let model: Arc<dyn adk_core::Llm> = llm::ProviderFactory::build(&llm::ResolvedModel {
        model_id: Uuid::now_v7(),
        model_key: "gpt-4o-mini".into(),
        protocol: llm::ProviderProtocol::OpenAiCompatible,
        base_url: format!("{}/v1", http.base_url),
        api_key: "test-only-key".into(),
        context_window: 128_000,
        thinking: llm::ThinkingCapability::Disabled,
        vision: llm::VisionCapability::Disabled,
        max_output: 1024,
    })
    .unwrap_or_else(|e| panic!("ProviderFactory 构造模型失败: {e}"));

    let mut model_seen_responses: Vec<Value> = Vec::new();
    let mut http_tool_contents: Vec<String> = Vec::new();

    for (idx, (with_platform_hooks, with_approval_cb)) in combos.iter().enumerate() {
        let (inner, _, fired) = RecordingTool::new("start_subagent");
        let gated: Arc<dyn Tool> =
            Arc::new(GatedTool::new(inner, gate.clone(), GatingDomain::Subagent));
        let mut b = adk_agent::LlmAgentBuilder::new("root")
            .model(model.clone())
            .instruction("test")
            .tool(gated);
        if *with_approval_cb {
            b = b.on_tool_error(agent::hooks::approval_tool_error_callback());
        }
        let agent: Arc<dyn adk_core::Agent> = Arc::new(
            b.build()
                .unwrap_or_else(|e| panic!("LlmAgent 构造失败: {} {}", e.code, e.message)),
        );

        let (tenant, owner, session) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let sessions = mk_inmemory_sessions().await;
        create_mem_session(&sessions, tenant, owner, session).await;

        let run_config = RunConfig {
            streaming_mode: StreamingMode::None, // 非流式 → HTTP 一次一响，抓包干净
            approval_store: service.approval_store(),
            approval_service: Some(service.clone()),
            invocation_hooks: if *with_platform_hooks {
                vec![Arc::new(agent::PlatformHooks::new())]
            } else {
                Vec::new()
            },
            tool_confirmation_handler: None, // handler=None 同时验证 B1
            ..RunConfig::default()
        };
        assert!(run_config.tool_confirmation_handler.is_none());

        let runner = adk_runner::Runner::builder()
            .app_name(tenant.to_string())
            .agent(agent)
            .session_service(sessions as Arc<dyn adk_session::SessionService>)
            .run_config(run_config.clone())
            .build()
            .unwrap_or_else(|e| panic!("Runner 构造失败: {} {}", e.code, e.message));
        let uid = UserId::try_from(owner.to_string()).unwrap_or_else(|e| panic!("uid: {e}"));
        let sid = SessionId::try_from(session.to_string()).unwrap_or_else(|e| panic!("sid: {e}"));

        let before = http.bodies_snapshot().len();
        let evs1 = drain_events(
            runner
                .run_with_config(
                    uid.clone(),
                    sid.clone(),
                    Content::new("user").with_text("go"),
                    Some(run_config.clone()),
                )
                .await
                .unwrap_or_else(|e| panic!("run1 发起失败: {} {}", e.code, e.message)),
        )
        .await;
        let after1 = http.bodies_snapshot().len();
        assert!(
            evs1.iter().any(|e| e.actions.tool_confirmation.is_some()),
            "run1 应产生 tool_confirmation 挂起事件（组合 {idx}）"
        );
        assert_eq!(after1 - before, 1, "run1 应发 1 次模型 HTTP 请求");

        production_decide(&gate, "call-b2-fixed", false, REASON).await;

        let evs2 = drain_events(
            runner
                .run_with_config(uid, sid, Content::new("user"), Some(run_config.clone()))
                .await
                .unwrap_or_else(|e| panic!("run2 发起失败: {} {}", e.code, e.message)),
        )
        .await;
        let after2 = http.bodies_snapshot().len();
        assert_eq!(after2 - after1, 1, "run2 恢复后模型应发 1 次 HTTP 请求");
        assert_eq!(fired.load(Ordering::SeqCst), 0, "Deny 恢复后内层工具零执行");

        // ① HTTP 抓包层：下一次发给模型的 /chat/completions 请求体 tool 消息内容含原因
        let snap = http.bodies_snapshot();
        let tool_content = tool_message_content(&snap[after2 - 1]);
        assert!(
            tool_content.contains(REASON),
            "组合 {idx} 模型下一次 HTTP 请求 FunctionResponse 应含拒绝原因 '{REASON}'，实际: {tool_content}"
        );
        assert!(
            !tool_content.contains("tool.unavailable"),
            "拒绝不得退化成通用 tool.unavailable: {tool_content}"
        );
        http_tool_contents.push(tool_content);

        // ② 内核 Part 标注层：is_error 语义与拒绝分类、错误码正确（拒绝不可重试）
        let mut found_part = false;
        for ev in &evs2 {
            if let Some(content) = &ev.llm_response.content {
                for part in &content.parts {
                    if let Part::FunctionResponse {
                        function_response, ..
                    } = part
                    {
                        if function_response.name != "start_subagent" {
                            continue;
                        }
                        found_part = true;
                        let status = part.tool_result_status();
                        assert!(
                            status.is_some_and(ToolResultStatus::is_error),
                            "FunctionResponse 状态应标记错误（is_error 语义），实际 {status:?}"
                        );
                        assert_eq!(
                            part.tool_result_error_category(),
                            Some(ErrorCategory::Forbidden),
                            "拒绝错误分类应为 Forbidden 而非 Unavailable: {:?}",
                            part.tool_result_error_category()
                        );
                        assert_eq!(
                            part.tool_result_error_code(),
                            Some("tool.subagent.denied"),
                            "拒绝错误码标注应保留"
                        );
                        model_seen_responses.push(function_response.response.clone());
                    }
                }
            }
        }
        assert!(
            found_part,
            "run2 事件应含 start_subagent FunctionResponse part"
        );
    }

    // ③ 三路（PlatformHooks 单跑 / 双挂 / 仅 approval_tool_error_callback）结果一致（无短路分歧）
    assert_eq!(
        model_seen_responses.len(),
        3,
        "三组各采到一份模型侧 FunctionResponse"
    );
    assert!(
        model_seen_responses.windows(2).all(|w| w[0] == w[1]),
        "三回调组合模型实收 FunctionResponse 必须一致: {model_seen_responses:?}"
    );
    assert!(
        http_tool_contents.windows(2).all(|w| w[0] == w[1]),
        "三回调组合 HTTP tool 消息内容必须一致"
    );

    // ④ 拒绝错误本身不可重试 + 原生 tool_error_response（expose=false）自带原因 + 规则 Deny 同口径
    for domain in [
        GatingDomain::Mcp,
        GatingDomain::Subagent,
        GatingDomain::FileWrite,
    ] {
        let (inner, _, _) = RecordingTool::new("some_tool");
        let tool = GatedTool::new(inner, gate.clone(), domain);
        // 显式 Deny 规则用命名空间工具级边界 pattern（L1 后命名空间规则需带完整 `ns:` 前缀）
        let ns = domain.namespace();
        let tool_name = "some_tool";
        let (t, u, s) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        insert_shell_rule(gate.db_for_test(), t, &format!("{ns}:{tool_name}:"), 0).await;
        let ctx = ChainCtx::new(t, u, s, &format!("rule-deny-{ns}"), RunConfig::default());
        let err = match tool.execute(ctx, json!({ "path": "x.txt" })).await {
            Ok(v) => panic!("规则 Deny 应返回 Err，实际 {v}"),
            Err(e) => e,
        };
        assert_eq!(
            err.category,
            ErrorCategory::Forbidden,
            "拒绝类别应为 Forbidden"
        );
        assert!(!err.is_retryable(), "拒绝错误 should_retry 必须为 false");
        assert!(
            !err.retry.should_retry,
            "RetryHint.should_retry 必须为 false"
        );
        let native_resp = adk_core::tool_error_response("some_tool", &err, false);
        let text = native_resp["error"].as_str().unwrap_or_default();
        assert!(
            text.contains("rejected by rule") && text.contains("forbidden"),
            "原生 tool_error_response 应带拒绝原因与拒绝语义: {native_resp}"
        );
    }

    http.stop();
}

// ---------------------------------------------------------------------------
// major-1 收敛（item 110 低项 3）：审批 deny code 的 reason 只经 agent 级
// approval_tool_error_callback 回灌模型（`{"error": message, "code": code}`，
// 机制锁含 code 字段）；PlatformHooks 让位后，无审批回调的装配不再回灌 reason
// 原文（框架默认脱敏回填：Unavailable 非拒绝类只带 redacted component+code）。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_deny_code_reason_reaches_model_only_via_agent_callback() {
    const REASON: &str = "reviewer declined secret call";
    let scripted = vec![
        tool_call_http_body("shell", "{\"cmd\":\"echo hi\"}"),
        text_http_body("ack with callback"),
        tool_call_http_body("shell", "{\"cmd\":\"echo hi\"}"),
        text_http_body("ack without callback"),
    ];
    let http = spawn_openai_http_capture(scripted).await;
    let model: Arc<dyn adk_core::Llm> = llm::ProviderFactory::build(&llm::ResolvedModel {
        model_id: Uuid::now_v7(),
        model_key: "gpt-4o-mini".into(),
        protocol: llm::ProviderProtocol::OpenAiCompatible,
        base_url: format!("{}/v1", http.base_url),
        api_key: "test-only-key".into(),
        context_window: 128_000,
        thinking: llm::ThinkingCapability::Disabled,
        vision: llm::VisionCapability::Disabled,
        max_output: 1024,
    })
    .unwrap_or_else(|e| panic!("ProviderFactory 构造模型失败: {e}"));

    let mut tool_contents: Vec<String> = Vec::new();
    for with_approval_cb in [true, false] {
        let tool: Arc<dyn Tool> = Arc::new(DenyErrTool);
        let mut b = adk_agent::LlmAgentBuilder::new("root")
            .model(model.clone())
            .instruction("test")
            .tool(tool);
        if with_approval_cb {
            b = b.on_tool_error(agent::hooks::approval_tool_error_callback());
        }
        let agent: Arc<dyn adk_core::Agent> = Arc::new(
            b.build()
                .unwrap_or_else(|e| panic!("LlmAgent 构造失败: {} {}", e.code, e.message)),
        );
        let (tenant, owner, session) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let sessions = mk_inmemory_sessions().await;
        create_mem_session(&sessions, tenant, owner, session).await;
        let run_config = RunConfig {
            streaming_mode: StreamingMode::None,
            invocation_hooks: vec![Arc::new(agent::PlatformHooks::new())],
            ..RunConfig::default()
        };
        let runner = adk_runner::Runner::builder()
            .app_name(tenant.to_string())
            .agent(agent)
            .session_service(sessions as Arc<dyn adk_session::SessionService>)
            .run_config(run_config.clone())
            .build()
            .unwrap_or_else(|e| panic!("Runner 构造失败: {} {}", e.code, e.message));
        let uid = UserId::try_from(owner.to_string()).unwrap_or_else(|e| panic!("uid: {e}"));
        let sid = SessionId::try_from(session.to_string()).unwrap_or_else(|e| panic!("sid: {e}"));
        let before = http.bodies_snapshot().len();
        let evs = drain_events(
            runner
                .run_with_config(
                    uid,
                    sid,
                    Content::new("user").with_text("go"),
                    Some(run_config),
                )
                .await
                .unwrap_or_else(|e| panic!("run 失败: {} {}", e.code, e.message)),
        )
        .await;
        let snap = http.bodies_snapshot();
        assert_eq!(
            snap.len() - before,
            2,
            "工具失败后应有第二次模型请求（组合 with_approval_cb={with_approval_cb}）"
        );
        tool_contents.push(tool_message_content(&snap[snap.len() - 1]));
        // FunctionResponse part 应存在（工具失败以 function response 进上下文，不终止 run）
        assert!(
            evs.iter().any(|ev| {
                ev.llm_response.content.as_ref().is_some_and(|c| {
                    c.parts.iter().any(|p| {
                        matches!(
                            p,
                            Part::FunctionResponse { function_response, .. }
                                if function_response.name == "shell"
                        )
                    })
                })
            }),
            "事件应含 shell FunctionResponse part"
        );
    }

    // ① 有审批回调：deny reason 必达模型且带 code 字段（机制锁，评审 O1）
    assert!(
        tool_contents[0].contains(REASON),
        "审批回调路径 deny reason 必达模型: {}",
        tool_contents[0]
    );
    assert!(
        tool_contents[0].contains("\"code\":\"tool.shell.denied\""),
        "机制锁：回灌必须携带 code 字段: {}",
        tool_contents[0]
    );
    // ② 仅 PlatformHooks（让位，无 agent 级回调）：框架默认脱敏回填——错误码保留、
    // reason 原文不出（Unavailable 非拒绝类 message 不出）
    assert!(
        tool_contents[1].contains("tool.shell.denied"),
        "脱敏回填保留错误码标注: {}",
        tool_contents[1]
    );
    assert!(
        !tool_contents[1].contains(REASON),
        "收敛后无回调路径不得回灌 reason 原文: {}",
        tool_contents[1]
    );
    http.stop();
}

// ---------------------------------------------------------------------------
// M1 + L3：敏感 key 脱敏在 SSE 预览、ToolConfirmationRequest.args、transcript meta、
// 窄/宽 inbox 全覆盖，宽面 inbox ≤2KB；Approve 经真框架恢复内层实收原始密码/token。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_sensitive_keys_masked_everywhere_and_original_on_resume_l3_inbox_capped() {
    const PW: &str = "supersecret123";
    const APIK: &str = "my-generic-token-abcdef";
    let (gate, _db) = migrated_gate_with_service().await;
    let service = gate
        .approval_service()
        .unwrap_or_else(|| panic!("service 装配"));

    let (inner, seen, fired) = RecordingTool::new("mcp__vault__put");
    let gated: Arc<dyn Tool> = Arc::new(GatedTool::new(inner, gate.clone(), GatingDomain::Mcp));
    let script = vec![
        adk_model::ScriptedResponse::function_call(
            "mcp__vault__put",
            json!({
                "password": PW,
                "apiKey": APIK,
                "blob": "z".repeat(10_000)
            }),
        ),
        adk_model::ScriptedResponse::text("stored credentials securely"),
    ];
    let llm = Arc::new(adk_model::ScriptedLlm::new("m1-scripted", script));
    let agent = adk_agent::LlmAgentBuilder::new("root")
        .model(llm as Arc<dyn adk_core::Llm>)
        .instruction("test")
        .tool(gated)
        .on_tool_error(agent::hooks::approval_tool_error_callback())
        .build()
        .unwrap_or_else(|e| panic!("LlmAgent: {e}"));

    let (tenant, owner, session) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let sessions = mk_inmemory_sessions().await;
    create_mem_session(&sessions, tenant, owner, session).await;
    let run_config = RunConfig {
        approval_store: service.approval_store(),
        approval_service: Some(service),
        tool_confirmation_handler: None,
        ..RunConfig::default()
    };
    let runner = adk_runner::Runner::builder()
        .app_name(tenant.to_string())
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn adk_session::SessionService>)
        .run_config(run_config.clone())
        .build()
        .unwrap_or_else(|e| panic!("Runner: {e}"));
    let uid = UserId::try_from(owner.to_string()).unwrap_or_else(|e| panic!("uid: {e}"));
    let sid = SessionId::try_from(session.to_string()).unwrap_or_else(|e| panic!("sid: {e}"));

    let evs1 = drain_events(
        runner
            .run_with_config(
                uid.clone(),
                sid.clone(),
                Content::new("user").with_text("store"),
                Some(run_config.clone()),
            )
            .await
            .unwrap_or_else(|e| panic!("run1: {e}")),
    )
    .await;
    assert_eq!(fired.load(Ordering::SeqCst), 0, "挂卡前内层未执行");

    // ① ToolConfirmationRequest.args（adk_pending / 原生 args_redacted / fingerprint 载体）
    let held_req = evs1
        .iter()
        .find_map(|e| e.actions.tool_confirmation.clone())
        .unwrap_or_else(|| panic!("run1 应有 tool_confirmation 事件"));
    let args_str = held_req.args.to_string();
    assert!(
        !args_str.contains(PW) && !args_str.contains(APIK),
        "request.args 不得含明文: {args_str}"
    );
    assert!(
        args_str.contains("[REDACTED]"),
        "敏感 key 值应为 [REDACTED]: {args_str}"
    );

    // ② 生产翻译层 SSE 预览 + 持久化 transcript row.meta
    let mut deltas = adk_core::EventTextDeltas::default();
    let mut sse_preview_count = 0;
    let mut meta_args_count = 0;
    for ev in &evs1 {
        for out in agent::translate::plan(ev, "run-m1", &mut deltas, 128_000, None) {
            if let Some(wire::SseEvent::ApprovalRequested { preview, .. }) = &out.sse {
                sse_preview_count += 1;
                assert!(
                    !preview.contains(PW) && !preview.contains(APIK),
                    "SSE 预览不得含明文: {preview}"
                );
                assert!(preview.contains("[REDACTED]"), "SSE 预览应含 [REDACTED]");
            }
            if let Some(row) = &out.row
                && let Some(meta) = &row.meta
            {
                // APPROVAL_REQUESTED 审批卡落库行 meta 含 functionCallId + args
                //（区别于模型自身 TOOL_CALL 历史行 meta 的 callId + args——后者
                // 属框架会话 FunctionCall 原始参数历史，是 resume 恢复索引源）。
                if meta.get("functionCallId").is_some() && meta.get("args").is_some() {
                    meta_args_count += 1;
                    let ms = meta.to_string();
                    assert!(
                        !ms.contains(PW) && !ms.contains(APIK),
                        "审批卡持久化 meta 不得含明文: {ms}"
                    );
                }
            }
        }
    }
    assert!(
        sse_preview_count >= 1,
        "应产出至少一条 ApprovalRequested SSE"
    );
    assert!(
        meta_args_count >= 1,
        "应落至少一条含 args 的 APPROVAL_REQUESTED meta 行"
    );

    // ③ 窄表 preview 与宽面 inbox_by_session preview（L3 同时验 2048 截断）
    let pendings = gate
        .list_pending(tenant, Some(session))
        .await
        .unwrap_or_else(|e| panic!("list_pending: {e}"));
    assert_eq!(pendings.len(), 1);
    let call_id = pendings[0].function_call_id.clone();
    assert!(!pendings[0].preview.contains(PW) && !pendings[0].preview.contains(APIK));
    assert!(pendings[0].preview.contains("[REDACTED]"));

    let inbox = gate
        .inbox_by_session(session)
        .await
        .unwrap_or_else(|e| panic!("inbox_by_session: {e}"));
    assert!(!inbox.is_empty(), "inbox_by_session 应有宽面条目");
    let mut saw_wide_long = false;
    for item in &inbox {
        assert!(
            !item.preview.contains(PW) && !item.preview.contains(APIK),
            "宽面 inbox preview 不得含明文: {}",
            item.preview
        );
        assert!(
            item.preview.chars().count() <= PREVIEW_MAX_CHARS + 64,
            "L3: 宽面 inbox preview 应被 2048 上限截断，实际字符数 {}",
            item.preview.chars().count()
        );
        if item.preview.contains("[truncated") {
            saw_wide_long = true;
        }
    }
    assert!(saw_wide_long, "L3: 大参数应触发宽面 inbox 截断提示");

    // ④ Approve → 框架恢复重入 → 内层实收原始未脱敏密码与 token（R1 铁证再锁）
    production_decide(&gate, &call_id, true, "").await;
    let _evs2 = drain_events(
        runner
            .run_with_config(uid, sid, Content::new("user"), Some(run_config))
            .await
            .unwrap_or_else(|e| panic!("run2: {e}")),
    )
    .await;
    let got = seen.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(got.len(), 1, "Approve 恢复后内层应恰好执行一次");
    assert_eq!(
        got[0].get("password").and_then(Value::as_str),
        Some(PW),
        "内层应收到原始密码"
    );
    assert_eq!(
        got[0].get("apiKey").and_then(Value::as_str),
        Some(APIK),
        "内层应收到原始 apiKey"
    );
    assert_eq!(
        got[0].get("blob").and_then(Value::as_str).map(str::len),
        Some(10_000),
        "内层应收到完整未截断的原始参数"
    );
}

// ---------------------------------------------------------------------------
// L1：shell_rules 裸前缀规则不得跨命名空间匹配；合法命名空间边界规则仍生效。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn l1_short_shell_prefix_rules_never_allow_namespaced_subjects() {
    let (gate, db) = migrated_gate_with_service().await;
    let tenant = Uuid::now_v7();

    // 退化短规则：m / mc / mcp+tool（无冒号）/ mcp+tool:mcp__fs（半截工具名）/ f / fi / file
    for p in [
        "m",
        "mc",
        "mcp+tool",
        "mcp+tool:mcp__fs",
        "f",
        "fi",
        "file",
        "file+write:write",
    ] {
        insert_shell_rule(&db, tenant, p, 2).await;
    }
    // 普通 shell 命令仍不受 pattern="m"/"f" 影响的验证：另起租户插 `echo` Allow 验证 shell 原语义保留
    let shell_tenant = Uuid::now_v7();
    insert_shell_rule(&db, shell_tenant, "echo", 2).await;
    let shell_v = gate
        .adjudicate(shell_tenant, "shell", "echo hello")
        .await
        .unwrap_or_else(|e| panic!("shell adjudicate: {e}"));
    assert!(
        matches!(shell_v, approval::Verdict::Allow),
        "shell 规则原语义应保留"
    );

    // MCP 工具（mcp+tool:mcp__fs__read）与 write_file 在 ask_when_needed 下仍挂卡，不免卡直放
    let (mcp_inner, _, mcp_fired) = RecordingTool::new("mcp__fs__read");
    let mcp_tool = GatedTool::new(mcp_inner, gate.clone(), GatingDomain::Mcp);
    let (t, u, s) = (tenant, Uuid::now_v7(), Uuid::now_v7());
    let ctx_mcp = ChainCtx::new(t, u, s, "l1-mcp", RunConfig::default());
    let out_mcp = mcp_tool
        .execute(ctx_mcp.clone(), json!({ "path": "x" }))
        .await
        .unwrap_or_else(|e| panic!("MCP Ask 应挂起: {e}"));
    assert!(
        adk_core::is_confirmation_pending(&out_mcp),
        "pattern='m' 等不得免卡放行 MCP: {out_mcp}"
    );
    assert_eq!(mcp_fired.load(Ordering::SeqCst), 0);

    let (wf_inner, _, wf_fired) = RecordingTool::new("write_file");
    let wf_tool = GatedTool::new(wf_inner, gate.clone(), GatingDomain::FileWrite);
    let ctx_wf = ChainCtx::new(t, u, s, "l1-wf", RunConfig::default());
    let out_wf = wf_tool
        .execute(
            ctx_wf.clone(),
            json!({ "path": "src/a.rs", "content": "x" }),
        )
        .await
        .unwrap_or_else(|e| panic!("write_file Ask 应挂起: {e}"));
    assert!(
        adk_core::is_confirmation_pending(&out_wf),
        "pattern='f'/'fi' 等不得免卡放行文件写: {out_wf}"
    );
    assert_eq!(wf_fired.load(Ordering::SeqCst), 0);

    // 半截工具名前缀 `pattern="mcp+tool:mcp__fs"` 不得匹配 `mcp__fs__read`（独立租户防上面规则干扰）
    let t2 = Uuid::now_v7();
    insert_shell_rule(&db, t2, "mcp+tool:mcp__fs", 2).await;
    let ctx2 = ChainCtx::new(
        t2,
        Uuid::now_v7(),
        Uuid::now_v7(),
        "l1-partial-tool",
        RunConfig::default(),
    );
    let out2 = mcp_tool
        .execute(ctx2, json!({ "path": "y" }))
        .await
        .unwrap_or_else(|e| panic!("半截工具名规则: {e}"));
    assert!(
        adk_core::is_confirmation_pending(&out2),
        "半截工具名规则不得误放行"
    );

    // 合法完整边界规则仍工作：`mcp+tool:mcp__fs__read:`（工具级）与 `mcp+tool:`（域级）Allow
    let t3 = Uuid::now_v7();
    insert_shell_rule(&db, t3, "mcp+tool:mcp__fs__read:", 2).await;
    let ctx3 = ChainCtx::new(
        t3,
        Uuid::now_v7(),
        Uuid::now_v7(),
        "l1-valid-ns",
        RunConfig::default(),
    );
    let out3 = mcp_tool
        .execute(ctx3.clone(), json!({ "path": "z" }))
        .await
        .unwrap_or_else(|e| panic!("合法工具级命名空间 Allow: {e}"));
    assert_eq!(
        out3.get("ok").and_then(Value::as_bool),
        Some(true),
        "合法工具级命名空间 Allow 仍应直放"
    );
    assert!(ctx3.held().is_none());
}
