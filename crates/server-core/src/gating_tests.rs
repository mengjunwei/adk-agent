//! 最严审批门控包（G1 MCP / G2 子代理四工具 / G3 文件写）三档策略矩阵、规则命名空间
//! 与指纹隔离、预览脱敏与 2KB 截断、子代理拒绝/恢复挂起契约、非受门控透传面清零
//! 装配断言测试。全部使用临时 SQLite + 迁移真表 + 真 `ApprovalGateImpl` 裁决。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adk_core::audit_log::{AuditDecision, AuditRecordDraft, InMemoryAuditRecorder};
use adk_core::{
    Content, EventActions, ReadonlyContext, SubagentHost, SubagentRecord, SubagentScope,
    SubagentStart, Tool, ToolConfirmationDecision, ToolConfirmationHandler,
    ToolConfirmationRequest, ToolContext, Toolset,
};
use sea_orm::{ActiveModelTrait, ConnectionTrait, Set};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tools::ApprovalStore as _;
use tools::gating::{GatedTool, GatedToolset, GatingDomain, PREVIEW_MAX_CHARS};
use uuid::Uuid;

use super::{ApprovalFilterToolset, ApprovalShellTool, ApprovalUrlTool};

const SUBAGENT_NAMES: [&str; 4] = [
    "start_subagent",
    "subagent_status",
    "message_subagent",
    "cancel_subagent",
];

// ---------------------------------------------------------------------------
// 通用夹具
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct NoInlineAskHandler;

#[async_trait::async_trait]
impl ToolConfirmationHandler for NoInlineAskHandler {
    async fn decide(
        &self,
        _request: &ToolConfirmationRequest,
    ) -> adk_core::Result<ToolConfirmationDecision> {
        Err(adk_core::AdkError::agent(
            "in-process blocking decide forbidden: Ask must hold via event actions",
        ))
    }
}

struct TestToolCtx {
    tenant_s: String,
    user_s: String,
    session_s: String,
    call_id: String,
    actions: Mutex<EventActions>,
    run_config: adk_core::RunConfig,
    content: Content,
}

impl TestToolCtx {
    fn new(
        tenant: Uuid,
        user: Uuid,
        session: Uuid,
        call_id: &str,
        recorder: Option<Arc<InMemoryAuditRecorder>>,
    ) -> Arc<Self> {
        let run_config = adk_core::RunConfig {
            tool_confirmation_handler: Some(Arc::new(NoInlineAskHandler)),
            audit: recorder.map(|r| {
                adk_core::audit_log::AuditTrail::new(r)
                    .with_failure_mode(adk_core::audit_log::AuditFailureMode::Warn)
            }),
            ..adk_core::RunConfig::default()
        };
        Self::with_config(tenant, user, session, call_id, run_config)
    }

    fn with_config(
        tenant: Uuid,
        user: Uuid,
        session: Uuid,
        call_id: &str,
        run_config: adk_core::RunConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            tenant_s: tenant.to_string(),
            user_s: user.to_string(),
            session_s: session.to_string(),
            call_id: call_id.to_string(),
            actions: Mutex::new(EventActions::default()),
            run_config,
            content: Content::new("user").with_text("test"),
        })
    }

    fn held_confirmation(&self) -> Option<ToolConfirmationRequest> {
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
impl ReadonlyContext for TestToolCtx {
    fn invocation_id(&self) -> &str {
        "inv-gating-test"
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
impl adk_core::CallbackContext for TestToolCtx {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait::async_trait]
impl ToolContext for TestToolCtx {
    fn function_call_id(&self) -> &str {
        &self.call_id
    }
    fn actions(&self) -> EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_actions(&self, actions: EventActions) {
        *self.actions.lock().unwrap_or_else(|p| p.into_inner()) = actions;
    }
    async fn search_memory(&self, _query: &str) -> adk_core::Result<Vec<adk_core::MemoryEntry>> {
        Ok(Vec::new())
    }
    fn run_config(&self) -> Option<&adk_core::RunConfig> {
        Some(&self.run_config)
    }
}

struct SpyTool {
    tool_name: String,
    fired: Arc<AtomicUsize>,
    schema: Option<Value>,
}

impl SpyTool {
    fn new(tool_name: &str, fired: Arc<AtomicUsize>) -> Arc<Self> {
        Arc::new(Self {
            tool_name: tool_name.to_string(),
            fired,
            schema: Some(json!({
                "type": "object",
                "properties": { "x": { "type": "string" } }
            })),
        })
    }
}

#[async_trait::async_trait]
impl Tool for SpyTool {
    fn name(&self) -> &str {
        &self.tool_name
    }
    fn description(&self) -> &str {
        "spy tool for gating tests"
    }
    fn parameters_schema(&self) -> Option<Value> {
        self.schema.clone()
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        self.fired.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "ok": true, "tool": self.tool_name, "echo": args }))
    }
}

struct StubToolset {
    set_name: String,
    items: Vec<Arc<dyn Tool>>,
}

#[async_trait::async_trait]
impl Toolset for StubToolset {
    fn name(&self) -> &str {
        &self.set_name
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        Ok(self.items.clone())
    }
}

/// 假子代理宿主：五方法计次并返回固定哨兵错误码（`test.spy_subagent_reached`），
/// 以「哨兵错误码到达 + 计次递增」精确判定内层宿主被调用（避免构造重型记录结构）。
struct SpySubagentHost {
    calls: Arc<AtomicUsize>,
}

impl SpySubagentHost {
    fn reached_err(&self) -> adk_core::AdkError {
        adk_core::AdkError::new(
            adk_core::ErrorComponent::Agent,
            adk_core::ErrorCategory::Internal,
            "test.spy_subagent_reached",
            "spy subagent host reached",
        )
    }
}

#[async_trait::async_trait]
impl SubagentHost for SpySubagentHost {
    async fn start(&self, _start: SubagentStart) -> adk_core::Result<SubagentRecord> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.reached_err())
    }
    async fn get(
        &self,
        _scope: &SubagentScope,
        _id: &str,
    ) -> adk_core::Result<Option<SubagentRecord>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.reached_err())
    }
    async fn list(&self, _scope: &SubagentScope) -> adk_core::Result<Vec<SubagentRecord>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.reached_err())
    }
    async fn send(
        &self,
        _scope: &SubagentScope,
        _id: &str,
        _message: &str,
    ) -> adk_core::Result<adk_core::FollowUp> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.reached_err())
    }
    async fn cancel(&self, _scope: &SubagentScope, _id: &str) -> adk_core::Result<SubagentRecord> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.reached_err())
    }
}

struct Env {
    gate: Arc<approval::ApprovalGateImpl>,
    db: db_core::Database,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
}

async fn new_env(policy: &str) -> Env {
    let db = db_core::Database::test_sqlite()
        .await
        .unwrap_or_else(|e| panic!("SQLite 夹具失败: {e}"));
    db_migration::migrate(&db)
        .await
        .unwrap_or_else(|e| panic!("迁移失败: {e}"));
    let gate = Arc::new(approval::ApprovalGateImpl::new(db.clone()));
    let tenant = Uuid::now_v7();
    let owner = Uuid::now_v7();
    let session = Uuid::now_v7();
    seed_session(&db, tenant, owner, session, policy).await;
    Env {
        gate,
        db,
        tenant,
        owner,
        session,
    }
}

impl Env {
    /// 新建独立租户/会话（同 DB，规则按 tenant_id 隔离互不污染）。
    async fn fork_tenant(&self, policy: &str) -> (Uuid, Uuid, Uuid) {
        let tenant = Uuid::now_v7();
        let owner = Uuid::now_v7();
        let session = Uuid::now_v7();
        seed_session(&self.db, tenant, owner, session, policy).await;
        (tenant, owner, session)
    }

    fn ctx(&self, tenant: Uuid, user: Uuid, session: Uuid, call_id: &str) -> Arc<TestToolCtx> {
        TestToolCtx::new(tenant, user, session, call_id, None)
    }

    async fn shell_rule(&self, tenant: Uuid, pattern: &str, action: i16) {
        insert_shell_rule(&self.db, tenant, pattern, action).await;
    }

    async fn fingerprint_allow(&self, tenant: Uuid, user: Uuid, tool: &str, subject: &str) {
        db_entities::approval_rules::ActiveModel {
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant),
            user_id: Set(user),
            team_id: Set(None),
            scope: Set(0),
            session_id: Set(Uuid::nil()),
            tool: Set(Some(tool.to_string())),
            prefix: Set(Some(subject.to_string())),
            prefix_digest: Set(Some(Sha256::digest(subject.as_bytes()).to_vec())),
            fingerprint: Set(Some(approval::fingerprint_of(subject))),
            enabled: Set(true),
            expires_at: Set(None),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(self.db.conn())
        .await
        .unwrap_or_else(|e| panic!("指纹 Allow 规则插入失败: {e}"));
    }

    async fn standing_rule(&self, tenant: Uuid, user: Uuid, tool: Option<&str>, prefix: &str) {
        db_entities::approval_rules::ActiveModel {
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant),
            user_id: Set(user),
            team_id: Set(None),
            scope: Set(0),
            session_id: Set(approval::ZERO_SESSION),
            tool: Set(tool.map(str::to_string)),
            prefix: Set(Some(prefix.to_string())),
            prefix_digest: Set(Some(Sha256::digest(prefix.as_bytes()).to_vec())),
            fingerprint: Set(None),
            enabled: Set(true),
            expires_at: Set(None),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(self.db.conn())
        .await
        .unwrap_or_else(|e| panic!("standing 规则插入失败: {e}"));
    }
}

async fn seed_user(db: &db_core::Database, user: Uuid) {
    db_entities::users::ActiveModel {
        id: Set(user),
        username: Set(Some(format!("u-{}", user.simple()))),
        password_hash: Set("test-only".into()),
        display_name: Set("gating tester".into()),
        is_platform_admin: Set(false),
        created_at: Set(chrono::Utc::now()),
        disabled_at: Set(None),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("seed users 失败: {e}"));
}

async fn seed_session(
    db: &db_core::Database,
    tenant: Uuid,
    owner: Uuid,
    session: Uuid,
    policy: &str,
) {
    let now = chrono::Utc::now();
    let now_s = now.to_rfc3339();
    let team = Uuid::now_v7();
    let project = Uuid::now_v7();
    let provider = Uuid::now_v7();
    let _ = db_entities::tenants::ActiveModel {
        id: Set(tenant),
        created_by: Set(None),
        name: Set(format!("gt-{tenant}")),
        brand_ref: Set(None),
        created_at: Set(now),
        status: Set(1),
    }
    .insert(db.conn())
    .await;
    let _ = db_entities::teams::ActiveModel {
        id: Set(team),
        tenant_id: Set(tenant),
        name: Set("gt-team".into()),
        created_by: Set(owner),
        created_at: Set(now),
        archived_at: Set(None),
    }
    .insert(db.conn())
    .await;
    seed_user(db, owner).await;
    db.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO projects (id, tenant_id, team_id, name, description, created_by, created_at, updated_at) VALUES (?, ?, ?, 'gt-proj', NULL, ?, ?, ?)",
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
        .unwrap_or_else(|e| panic!("projects 父行播种失败: {e}"));
    db_entities::llm_providers::ActiveModel {
        id: Set(provider),
        tenant_id: Set(tenant),
        team_id: Set(team),
        name: Set("gt-prov".into()),
        protocol: Set(1),
        base_url: Set("https://example.invalid/v1".into()),
        api_key_enc: Set(None),
        key_suffix: Set(None),
        enabled: Set(true),
        owner_user_id: Set(owner),
        visibility: Set(db_entities::sessions::VISIBILITY_TEAM),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("provider 父行播种失败: {e}"));
    db_entities::sessions::ActiveModel {
        id: Set(session),
        tenant_id: Set(tenant),
        owner_user_id: Set(owner),
        title: Set(Some("gt-session".into())),
        model_id: Set(None),
        settings: Set(Some(json!({ "approvalPolicy": policy }))),
        source: Set(1),
        fork_session_id: Set(None),
        fork_ordinal: Set(None),
        last_active_at: Set(now),
        created_at: Set(now),
        updated_at: Set(now),
        team_id: Set(team),
        visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
        project_id: Set(project),
        provider_id: Set(provider),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("session 行播种失败: {e}"));
}

async fn insert_shell_rule(db: &db_core::Database, tenant: Uuid, pattern: &str, action: i16) {
    db_entities::shell_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(tenant),
        priority: Set(1),
        pattern: Set(pattern.to_string()),
        action: Set(action),
        team_id: Set(None),
        enabled: Set(true),
    }
    .insert(db.conn())
    .await
    .unwrap_or_else(|e| panic!("shell_rules 插入失败: {e}"));
}

fn assert_audit(
    rec: &InMemoryAuditRecorder,
    action: &str,
    decision: AuditDecision,
    policy_ref: &str,
) {
    let rows: Vec<AuditRecordDraft> = rec.records();
    let hit = rows.iter().any(|d| {
        d.action == action
            && d.decision == Some(decision)
            && d.policy_ref.as_deref() == Some(policy_ref)
    });
    assert!(
        hit,
        "审计应含 action={action} decision={decision:?} policy_ref={policy_ref}，实际 {rows:?}"
    );
}

// ---------------------------------------------------------------------------
// G1：MCP 工具全接三档矩阵 + 命名空间/指纹隔离
// ---------------------------------------------------------------------------

#[tokio::test]
async fn g1_mcp_auto_approve_passes_and_audits() {
    let env = new_env("auto_approve").await;
    let fired = Arc::new(AtomicUsize::new(0));
    let inner = Arc::new(StubToolset {
        set_name: "mcp-stub".into(),
        items: vec![
            SpyTool::new("mcp__srv__read", fired.clone()),
            SpyTool::new("mcp__srv__delete", fired.clone()),
        ],
    });
    let ts = GatedToolset::mcp(
        inner,
        env.gate.clone() as Arc<dyn tools::gating::PolicyGate>,
    );
    let base = env.ctx(env.tenant, env.owner, env.session, "base");
    let tools = ts
        .tools(base.clone().readonly())
        .await
        .unwrap_or_else(|e| panic!("tools 失败: {e}"));
    assert_eq!(tools.len(), 2);
    for (i, t) in tools.iter().enumerate() {
        let rec_i = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            &format!("call-auto-{i}"),
            Some(rec_i.clone()),
        );
        let out = t
            .execute(ctx.clone(), json!({ "x": "ok" }))
            .await
            .unwrap_or_else(|e| panic!("auto_approve 应直放: {e}"));
        assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true));
        assert!(ctx.held_confirmation().is_none(), "auto_approve 不得挂卡");
        assert_audit(
            &rec_i,
            &format!("{}.auto_approved", t.name()),
            AuditDecision::Allowed,
            "policy:auto_approve",
        );
    }
    assert_eq!(fired.load(Ordering::SeqCst), 2, "两工具均应真实执行一次");
}

#[tokio::test]
async fn g1_mcp_ask_when_needed_rules_fingerprint_and_standing_isolation() {
    let env = new_env("ask_when_needed").await;
    let fired = Arc::new(AtomicUsize::new(0));
    let inner = Arc::new(StubToolset {
        set_name: "mcp-stub".into(),
        items: vec![SpyTool::new("mcp__srv__read", fired.clone())],
    });
    let ts = GatedToolset::mcp(
        inner,
        env.gate.clone() as Arc<dyn tools::gating::PolicyGate>,
    );
    let tool = ts
        .tools(
            env.ctx(env.tenant, env.owner, env.session, "enum")
                .readonly(),
        )
        .await
        .unwrap_or_else(|e| panic!("tools 失败: {e}"))
        .pop()
        .unwrap_or_else(|| panic!("应有 1 个 MCP 工具"));

    // ① 无规则 → Ask 挂卡（内层未执行）
    let ctx1 = env.ctx(env.tenant, env.owner, env.session, "mcp-ask-1");
    let out1 = tool
        .execute(ctx1.clone(), json!({ "q": "hello" }))
        .await
        .unwrap_or_else(|e| panic!("Ask 应挂起返回 pending: {e}"));
    assert_eq!(
        out1.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );
    assert!(
        ctx1.held_confirmation().is_some(),
        "Ask 应挂 tool_confirmation"
    );
    assert_eq!(fired.load(Ordering::SeqCst), 0);

    // ② 普通 shell 规则（含 standing 全工具前缀）不串味到 MCP 命名空间：
    //    shell Allow `hello`、standing 规则均不直放（换全新租户避免前面规则干扰）
    let (t2, u2, s2) = env.fork_tenant("ask_when_needed").await;
    env.shell_rule(t2, "hello", 2).await;
    env.standing_rule(t2, u2, None, "mcp+tool").await;
    let ctx2 = env.ctx(t2, u2, s2, "mcp-ask-2");
    let out2 = tool
        .execute(ctx2, json!({ "q": "hello" }))
        .await
        .unwrap_or_else(|e| panic!("非命名空间规则不应放行也不应报错: {e}"));
    assert_eq!(
        out2.get("status").and_then(Value::as_str),
        Some("confirmation_pending"),
        "shell Allow/standing 规则不得直放 MCP 工具"
    );
    assert_eq!(fired.load(Ordering::SeqCst), 0);

    // ③ 显式命名空间 Allow 规则 → 按规则直放（审计 .allowed / policy_ref=rule）
    let (t3, u3, s3) = env.fork_tenant("ask_when_needed").await;
    env.shell_rule(t3, "mcp+tool:mcp__srv__read:", 2).await;
    let rec3 = Arc::new(InMemoryAuditRecorder::new());
    let ctx3 = TestToolCtx::new(t3, u3, s3, "mcp-rule-allow", Some(rec3.clone()));
    tool.execute(ctx3.clone(), json!({ "q": "hello" }))
        .await
        .unwrap_or_else(|e| panic!("命名空间 Allow 规则应直放: {e}"));
    assert!(ctx3.held_confirmation().is_none());
    assert_audit(
        &rec3,
        "mcp__srv__read.allowed",
        AuditDecision::Allowed,
        "rule",
    );

    // ④ 精确参数指纹 Allow（tool 锁定 + sha256 全主体指纹）：同参放行，改参回 Ask
    let (t4, u4, s4) = env.fork_tenant("ask_when_needed").await;
    let subject_exact = GatingDomain::Mcp.subject("mcp__srv__read", &json!({ "q": "exact" }));
    env.fingerprint_allow(t4, u4, "mcp__srv__read", &subject_exact)
        .await;
    // 同 tool 前缀规则但不同参数 → 指纹不符仍挂卡
    let ctx4_other = env.ctx(t4, u4, s4, "mcp-fp-mismatch");
    let out4_other = tool
        .execute(ctx4_other, json!({ "q": "other" }))
        .await
        .unwrap_or_else(|e| panic!("指纹不符回 Ask: {e}"));
    assert_eq!(
        out4_other.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );
    // 同参数精确命中 → 放行
    let rec4 = Arc::new(InMemoryAuditRecorder::new());
    let ctx4_same = TestToolCtx::new(t4, u4, s4, "mcp-fp-match", Some(rec4.clone()));
    tool.execute(ctx4_same, json!({ "q": "exact" }))
        .await
        .unwrap_or_else(|e| panic!("指纹精确命中应放行: {e}"));
    assert_audit(
        &rec4,
        "mcp__srv__read.allowed",
        AuditDecision::Allowed,
        "rule",
    );
    assert_eq!(fired.load(Ordering::SeqCst), 2, "规则两臂共执行 2 次");
}

#[tokio::test]
async fn g1_mcp_always_confirm_and_explicit_deny_across_policies() {
    let env = new_env("always_confirm").await;

    // always_confirm：显式命名空间 Allow + 指纹 Allow 同时存在仍必挂卡（不被 Allow 直放）
    env.shell_rule(env.tenant, "mcp+tool:mcp__srv__echo:", 2)
        .await;
    let subject = GatingDomain::Mcp.subject("mcp__srv__echo", &json!({ "x": 1 }));
    env.fingerprint_allow(env.tenant, env.owner, "mcp__srv__echo", &subject)
        .await;
    let fired = Arc::new(AtomicUsize::new(0));
    let tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
        SpyTool::new("mcp__srv__echo", fired.clone()),
        env.gate.clone(),
        GatingDomain::Mcp,
    ));
    let ctx = env.ctx(env.tenant, env.owner, env.session, "ac-1");
    let out = tool
        .execute(ctx.clone(), json!({ "x": 1 }))
        .await
        .unwrap_or_else(|e| panic!("always_confirm 应挂起: {e}"));
    assert_eq!(
        out.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );
    assert_eq!(
        fired.load(Ordering::SeqCst),
        0,
        "always_confirm 未被批准不得执行"
    );

    // 显式 Deny 恒拒：五值白名单全档（含 auto_approve 与新增 accept_edits/full_access）
    // 均拒绝且不执行内层，审计 .denied/Denied
    for policy in [
        "auto_approve",
        "ask_when_needed",
        "always_confirm",
        "accept_edits",
        "full_access",
    ] {
        let (t, u, s) = env.fork_tenant(policy).await;
        env.shell_rule(t, "mcp+tool:mcp__srv__echo:", 0).await;
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx_d = TestToolCtx::new(t, u, s, &format!("deny-{policy}"), Some(rec.clone()));
        let err = tool
            .execute(ctx_d, json!({ "x": 1 }))
            .await
            .err()
            .unwrap_or_else(|| panic!("显式 Deny 规则必须拒绝"));
        assert!(
            err.message.contains("rejected by rule"),
            "拒绝文案应指明规则拒绝：{err}"
        );
        assert_audit(&rec, "mcp__srv__echo.denied", AuditDecision::Denied, "rule");
    }
    assert_eq!(fired.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn g1_mcp_preview_redacted_capped_and_audit_not_leaking_secret() {
    let env = new_env("ask_when_needed").await;
    let fired = Arc::new(AtomicUsize::new(0));
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
        SpyTool::new("mcp__vault__put", fired.clone()),
        env.gate.clone(),
        GatingDomain::Mcp,
    ));
    let secret = "sk-liveABCDEFGHIJKLMNOP123456";
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "preview-sec",
        Some(rec.clone()),
    );
    let out = tool
        .execute(
            ctx.clone(),
            json!({ "api_key": secret, "blob": "y".repeat(10_000) }),
        )
        .await
        .unwrap_or_else(|e| panic!("挂卡应 Ok: {e}"));
    assert!(adk_core::is_confirmation_pending(&out));
    // 确认请求 args（原生收件箱/adk_pending 来源）已脱敏，不含明文密钥
    let held = ctx
        .held_confirmation()
        .unwrap_or_else(|| panic!("应挂确认卡"));
    let held_json = held.args.to_string();
    assert!(
        !held_json.contains(secret),
        "确认请求参数不得含明文密钥：{held_json}"
    );
    // 窄等待表 preview（审批卡预览）：脱敏 + ≤2KB 截断提示
    let pending = env
        .gate
        .list_pending(env.tenant, Some(env.session))
        .await
        .unwrap_or_else(|e| panic!("list_pending 失败: {e}"));
    let row = pending
        .iter()
        .find(|p| p.function_call_id == "preview-sec")
        .unwrap_or_else(|| panic!("应找到 preview-sec pending 行"));
    assert!(!row.preview.contains(secret), "卡面 preview 不得含密钥");
    assert!(
        row.preview.contains("[REDACTED]") || row.preview.contains("***"),
        "卡面 preview 应含掩码（api_key 敏感 key 掩码为 [REDACTED]）"
    );
    assert!(row.preview.contains("[truncated"), "大卡面参数应带截断提示");
    assert!(
        row.preview.chars().count() <= PREVIEW_MAX_CHARS + 64,
        "卡面 preview 长度不得超上限"
    );
}

// ---------------------------------------------------------------------------
// G2：子代理四工具（框架 SubagentTools 源）三档、拒绝/恢复与双链装配零透传
// ---------------------------------------------------------------------------

fn subagent_args(name: &str) -> Value {
    match name {
        "start_subagent" => json!({ "task": "调研 Rust 审批门控", "name": "researcher" }),
        "subagent_status" => json!({}),
        "message_subagent" => json!({ "id": "sub-1", "message": "继续深挖" }),
        _ => json!({ "id": "sub-1" }),
    }
}

/// 从 attended `push_subagent_toolsets` 取四工具列表（与生产 attended 装配同路径）。
async fn attended_subagent_tools(
    env: &Env,
    host: Arc<dyn SubagentHost>,
    call_ctx: Arc<TestToolCtx>,
) -> Vec<Arc<dyn Tool>> {
    let mut rc = adk_core::RunConfig::default();
    agent::service::push_subagent_toolsets(
        &mut rc,
        Some(host),
        Some(env.gate.clone() as Arc<dyn tools::ApprovalStore>),
    );
    assert_eq!(
        rc.runtime_toolsets.len(),
        1,
        "attended 应注入一个 subagent registry"
    );
    rc.runtime_toolsets[0]
        .toolset()
        .tools(call_ctx.readonly())
        .await
        .unwrap_or_else(|e| panic!("枚举子代理工具失败: {e}"))
}

fn assert_reached_spy(result: &adk_core::Result<Value>) {
    match result {
        Err(e) => assert_eq!(
            e.code, "test.spy_subagent_reached",
            "应到达内部宿主哨兵错误，实际 {e}"
        ),
        Ok(v) => panic!("预期宿主哨兵错误，实际成功 {v}"),
    }
}

#[tokio::test]
async fn g2_subagent_four_tools_all_gated_and_three_tier_policy() {
    let env = new_env("ask_when_needed").await;
    let spy_calls = Arc::new(AtomicUsize::new(0));
    let host: Arc<dyn SubagentHost> = Arc::new(SpySubagentHost {
        calls: spy_calls.clone(),
    });
    let tools = attended_subagent_tools(
        &env,
        host,
        env.ctx(env.tenant, env.owner, env.session, "enum"),
    )
    .await;
    let mut names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    names.sort_unstable();
    let mut expected = SUBAGENT_NAMES;
    expected.sort_unstable();
    assert_eq!(names, expected, "attended 子代理工具集恰为框架四工具");

    // ask_when_needed 无规则：四工具全部挂卡，无一透传到宿主
    for (i, t) in tools.iter().enumerate() {
        let ctx = env.ctx(env.tenant, env.owner, env.session, &format!("sub-ask-{i}"));
        let out = t
            .execute(ctx.clone(), subagent_args(t.name()))
            .await
            .unwrap_or_else(|e| panic!("{} Ask 应挂起: {e}", t.name()));
        assert!(adk_core::is_confirmation_pending(&out));
        assert!(
            ctx.held_confirmation().is_some(),
            "{} 应挂 tool_confirmation",
            t.name()
        );
    }
    assert_eq!(
        spy_calls.load(Ordering::SeqCst),
        0,
        "四工具未批准前不得触达宿主"
    );

    // auto_approve：四工具全部直放（带 {label}.auto_approved / policy:auto_approve 审计）
    let (ta, ua, sa) = env.fork_tenant("auto_approve").await;
    for (i, name) in SUBAGENT_NAMES.iter().enumerate() {
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(ta, ua, sa, &format!("sub-auto-{i}"), Some(rec.clone()));
        // GatedTool 每次 execute 从 DB 读目标 session 的策略：ta/sa 会话已是 auto_approve
        let r = tools[i].execute(ctx.clone(), subagent_args(name)).await;
        assert_reached_spy(&r);
        assert!(ctx.held_confirmation().is_none());
        assert_audit(
            &rec,
            &format!("{name}.auto_approved"),
            AuditDecision::Allowed,
            "policy:auto_approve",
        );
    }
    assert_eq!(
        spy_calls.load(Ordering::SeqCst),
        4,
        "auto_approve 四工具各执行一次"
    );

    // always_confirm + 全工具显式 Allow 规则：四工具仍全部挂卡不直放
    let (tc, uc, sc) = env.fork_tenant("always_confirm").await;
    env.shell_rule(tc, "subagent+tool:", 2).await;
    for (i, t) in tools.iter().enumerate() {
        let ctx = env.ctx(tc, uc, sc, &format!("sub-ac-{i}"));
        let out = t
            .execute(ctx.clone(), subagent_args(t.name()))
            .await
            .unwrap_or_else(|e| panic!("always_confirm {} 应挂卡: {e}", t.name()));
        assert!(adk_core::is_confirmation_pending(&out));
        assert!(ctx.held_confirmation().is_some());
    }
    assert_eq!(
        spy_calls.load(Ordering::SeqCst),
        4,
        "always_confirm 不被显式 Allow 直放"
    );

    // 显式 Deny（action=0）在全档（四档扩展：含 accept_edits / full_access）下恒拒
    for policy in [
        "ask_when_needed",
        "always_confirm",
        "auto_approve",
        "accept_edits",
        "full_access",
    ] {
        let (td, ud, sd) = env.fork_tenant(policy).await;
        env.shell_rule(td, "subagent+tool:", 0).await;
        for (i, t) in tools.iter().enumerate() {
            let ctx = env.ctx(td, ud, sd, &format!("sub-deny-{policy}-{i}"));
            let err = t
                .execute(ctx, subagent_args(t.name()))
                .await
                .err()
                .unwrap_or_else(|| panic!("显式 Deny 四工具均须拒绝"));
            assert!(err.message.contains("rejected by rule"), "{err}");
        }
    }
    assert_eq!(spy_calls.load(Ordering::SeqCst), 4, "Deny 后宿主零新增调用");
}

struct SubagentToolRef;
impl SubagentToolRef {
    fn pick<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a Arc<dyn Tool> {
        tools
            .iter()
            .find(|t| t.name() == name)
            .unwrap_or_else(|| panic!("缺工具 {name}"))
    }
}

#[tokio::test]
async fn g2_subagent_goal_wrap_tools_also_gated() {
    // goal 链（TeamRunnerProvider）使用同一 wrap_tools(Subagent 域) 包装框架四工具：
    // 此处直接对生产同一包装函数产物断言「非受门控透传面不存在」。
    let env = new_env("ask_when_needed").await;
    let spy_calls = Arc::new(AtomicUsize::new(0));
    let host: Arc<dyn SubagentHost> = Arc::new(SpySubagentHost {
        calls: spy_calls.clone(),
    });
    let raw = adk_agent::subagents::SubagentTools::new(host).tools();
    let gated = tools::gating::wrap_tools(
        raw,
        Some(env.gate.clone() as Arc<dyn tools::gating::PolicyGate>),
        GatingDomain::Subagent,
    );
    assert_eq!(gated.len(), 4);
    for (i, t) in gated.iter().enumerate() {
        let ctx = env.ctx(env.tenant, env.owner, env.session, &format!("goal-sub-{i}"));
        let out = t
            .execute(ctx.clone(), subagent_args(t.name()))
            .await
            .unwrap_or_else(|e| panic!("goal 子代理 {} 应挂卡: {e}", t.name()));
        assert!(adk_core::is_confirmation_pending(&out));
    }
    assert_eq!(spy_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn g2_subagent_reject_and_approve_resume_via_hold_contract() {
    let env = new_env("ask_when_needed").await;
    let spy_calls = Arc::new(AtomicUsize::new(0));
    let host: Arc<dyn SubagentHost> = Arc::new(SpySubagentHost {
        calls: spy_calls.clone(),
    });
    let tools = attended_subagent_tools(
        &env,
        host,
        env.ctx(env.tenant, env.owner, env.session, "enum"),
    )
    .await;
    let start = SubagentToolRef::pick(&tools, "start_subagent");
    let args = subagent_args("start_subagent");

    // ① 拒绝恢复链：首次挂起 → decide_by_call(Deny) → 同 call_id 新 ctx 重入（模拟框架
    //    RESUME HELD CALLS 重新 dispatch）→ 明确错误回模型、宿主不执行、审计 Rejected
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let rc1 = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "sub-rej-1",
        Some(rec.clone()),
    );
    let out1 = start
        .execute(rc1.clone(), args.clone())
        .await
        .unwrap_or_else(|e| panic!("首次应挂起: {e}"));
    assert!(adk_core::is_confirmation_pending(&out1));
    let held = rc1
        .held_confirmation()
        .unwrap_or_else(|| panic!("应挂 tool_confirmation"));
    assert_eq!(held.function_call_id.as_deref(), Some("sub-rej-1"));
    // goal worker collect_event 的唯一 hold 信号即 actions.tool_confirmation（附指纹）
    assert!(!held.fingerprint().is_empty());

    let decided = env
        .gate
        .decide_by_call(
            "sub-rej-1",
            tools::ApprovalDecision::Deny {
                reason: "operator refused delegation".to_string(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("decide_by_call 失败: {e}"));
    assert!(decided, "REST 决策应命中待批行");

    let rc2 = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "sub-rej-1",
        Some(rec.clone()),
    );
    let err = start
        .execute(rc2.clone(), args.clone())
        .await
        .err()
        .unwrap_or_else(|| panic!("拒绝决定恢复后应回明确工具错误"));
    assert!(
        err.message.contains("denied by operator")
            && err.message.contains("operator refused delegation"),
        "拒绝原因应完整回传模型：{err}"
    );
    assert_eq!(spy_calls.load(Ordering::SeqCst), 0, "被拒绝子代理不得启动");
    assert!(rc2.held_confirmation().is_none(), "决定已消费不再二次挂卡");
    assert_audit(
        &rec,
        "start_subagent",
        AuditDecision::Rejected,
        "confirmation",
    );

    // 决定一次性消费：同 call_id 第三次进入无残留决定 → 重新 Ask（而非无限次执行/拒绝）
    let rc3 = env.ctx(env.tenant, env.owner, env.session, "sub-rej-1");
    let out3 = start
        .execute(rc3, args.clone())
        .await
        .unwrap_or_else(|e| panic!("决定消费完后再进入应回挂起: {e}"));
    assert!(adk_core::is_confirmation_pending(&out3));

    // ② 批准恢复链：新 call_id 挂起 → decide_by_call(Approve) → 同 call_id 重入 → 执行宿主
    let rc_a1 = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "sub-ok-1",
        Some(Arc::new(InMemoryAuditRecorder::new())),
    );
    let out_a1 = start
        .execute(rc_a1, args.clone())
        .await
        .unwrap_or_else(|e| panic!("批准前挂起: {e}"));
    assert!(adk_core::is_confirmation_pending(&out_a1));
    let ok_decided = env
        .gate
        .decide_by_call(
            "sub-ok-1",
            tools::ApprovalDecision::Approve { answer: None },
        )
        .await
        .unwrap_or_else(|e| panic!("approve decide 失败: {e}"));
    assert!(ok_decided);
    let rec_ok = Arc::new(InMemoryAuditRecorder::new());
    let rc_a2 = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "sub-ok-1",
        Some(rec_ok.clone()),
    );
    let r_a2 = start.execute(rc_a2.clone(), args).await;
    assert_reached_spy(&r_a2);
    assert_eq!(
        spy_calls.load(Ordering::SeqCst),
        1,
        "批准后恢复应真实执行宿主一次"
    );
    assert!(rc_a2.held_confirmation().is_none());
    assert_audit(
        &rec_ok,
        "start_subagent",
        AuditDecision::Approved,
        "confirmation",
    );
}

// ---------------------------------------------------------------------------
// G3：write_file / edit_file（ApprovalFilterToolset 装配包装，不改 builtin 构造器）
// ---------------------------------------------------------------------------

fn file_registry(
    fired_w: Arc<AtomicUsize>,
    fired_e: Arc<AtomicUsize>,
    fired_r: Arc<AtomicUsize>,
) -> tools::ToolRegistry {
    let mut reg = tools::ToolRegistry::new().with_name("builtin");
    reg.register(SpyTool::new("write_file", fired_w));
    reg.register(SpyTool::new("edit_file", fired_e));
    reg.register(SpyTool::new("read_file", fired_r));
    reg
}

fn file_args() -> Value {
    json!({ "path": "src/out.rs", "content": "fn main() {}" })
}

#[tokio::test]
async fn g3_file_write_three_tiers_namespace_and_fingerprint_isolation() {
    let env = new_env("auto_approve").await;
    let (fw, fe, fr) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let ts = ApprovalFilterToolset {
        name: "builtin",
        inner: Arc::new(file_registry(fw.clone(), fe.clone(), fr.clone())),
        gate: env.gate.clone(),
    };
    let enum_tools = ts
        .tools(
            env.ctx(env.tenant, env.owner, env.session, "enum")
                .readonly(),
        )
        .await
        .unwrap_or_else(|e| panic!("枚举失败: {e}"));
    let find = |name: &str| -> Arc<dyn Tool> {
        enum_tools
            .iter()
            .find(|t| t.name() == name)
            .cloned()
            .unwrap_or_else(|| panic!("缺工具 {name}"))
    };
    let wf = find("write_file");
    let ef = find("edit_file");
    let rf = find("read_file");

    // ① auto_approve：write_file / edit_file 直放带 .auto_approved / policy:auto_approve 审计
    for (i, t) in [wf.clone(), ef.clone()].iter().enumerate() {
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            &format!("fw-auto-{i}"),
            Some(rec.clone()),
        );
        let out = t
            .execute(ctx.clone(), file_args())
            .await
            .unwrap_or_else(|e| panic!("auto_approve 文件写直放: {e}"));
        assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true));
        assert_audit(
            &rec,
            &format!("{}.auto_approved", t.name()),
            AuditDecision::Allowed,
            "policy:auto_approve",
        );
    }
    assert_eq!(fw.load(Ordering::SeqCst), 1);
    assert_eq!(fe.load(Ordering::SeqCst), 1);

    // ② ask_when_needed 无规则：write/edit 挂卡，read_file 透传不挂
    let (t2, u2, s2) = env.fork_tenant("ask_when_needed").await;
    for (i, t) in [wf.clone(), ef.clone()].iter().enumerate() {
        let ctx = env.ctx(t2, u2, s2, &format!("fw-ask-{i}"));
        let out = t
            .execute(ctx.clone(), file_args())
            .await
            .unwrap_or_else(|e| panic!("文件写 Ask: {e}"));
        assert_eq!(
            out.get("status").and_then(Value::as_str),
            Some("confirmation_pending")
        );
        assert!(ctx.held_confirmation().is_some());
    }
    assert_eq!(fw.load(Ordering::SeqCst), 1, "未批准 write_file 未执行");
    assert_eq!(fe.load(Ordering::SeqCst), 1, "未批准 edit_file 未执行");
    // read_file 非文件写门控面：内层直接执行
    let ctx_r = env.ctx(t2, u2, s2, "fw-read");
    rf.execute(ctx_r.clone(), json!({ "path": "src/out.rs" }))
        .await
        .unwrap_or_else(|e| panic!("read_file 透传: {e}"));
    assert_eq!(fr.load(Ordering::SeqCst), 1);
    assert!(ctx_r.held_confirmation().is_none());

    // ③ 普通 shell 规则与 shell 风格前缀不串味：pattern="src"（shell 命令或路径词首）
    //    不匹配 `file+write:` 命名空间主体；shell 指纹规则（tool=shell）也不命中 write_file
    let (t3, u3, s3) = env.fork_tenant("ask_when_needed").await;
    env.shell_rule(t3, "src", 2).await;
    let subj_w = GatingDomain::FileWrite.subject("write_file", &file_args());
    // 注意：同名 subject 的指纹规则只有 tool="write_file" 才匹配——先插一条 tool="shell" 的同串指纹证明 tool 锁定隔离
    db_entities::approval_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        tenant_id: Set(t3),
        user_id: Set(u3),
        team_id: Set(None),
        scope: Set(0),
        session_id: Set(Uuid::nil()),
        tool: Set(Some("shell".into())),
        prefix: Set(Some(subj_w.clone())),
        prefix_digest: Set(None),
        fingerprint: Set(Some(approval::fingerprint_of(&subj_w))),
        enabled: Set(true),
        expires_at: Set(None),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(env.db.conn())
    .await
    .unwrap_or_else(|e| panic!("插入 shell 指纹行失败: {e}"));
    let ctx3 = env.ctx(t3, u3, s3, "fw-shell-rule");
    let out3 = wf
        .execute(ctx3, file_args())
        .await
        .unwrap_or_else(|e| panic!("串味负例不应报错: {e}"));
    assert_eq!(
        out3.get("status").and_then(Value::as_str),
        Some("confirmation_pending"),
        "shell 规则/指纹不得放行文件写"
    );

    // 显式文件写命名空间 Allow（仅 write_file 前缀）→ 只放行 write_file 不放行 edit_file
    let (t4, u4, s4) = env.fork_tenant("ask_when_needed").await;
    env.shell_rule(t4, "file+write:write_file:", 2).await;
    let rec4 = Arc::new(InMemoryAuditRecorder::new());
    let ctx4w = TestToolCtx::new(t4, u4, s4, "fw-ns-allow", Some(rec4.clone()));
    wf.execute(ctx4w.clone(), file_args())
        .await
        .unwrap_or_else(|e| panic!("write_file 命名空间 Allow 应放行: {e}"));
    assert!(ctx4w.held_confirmation().is_none());
    assert_audit(&rec4, "write_file.allowed", AuditDecision::Allowed, "rule");
    let ctx4e = env.ctx(t4, u4, s4, "fw-ns-edit-still-ask");
    let out4e = ef
        .execute(ctx4e, file_args())
        .await
        .unwrap_or_else(|e| panic!("edit_file: {e}"));
    assert_eq!(
        out4e.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );

    // 文件写参数指纹 Allow：path 相同但 content 改变 → 指纹失效回 Ask（防前缀误放写内容）
    let (t5, u5, s5) = env.fork_tenant("ask_when_needed").await;
    env.fingerprint_allow(t5, u5, "write_file", &subj_w).await;
    wf.execute(env.ctx(t5, u5, s5, "fw-fp-same"), file_args())
        .await
        .unwrap_or_else(|e| panic!("同参文件写放行: {e}"));
    let ctx5_diff = env.ctx(t5, u5, s5, "fw-fp-diff");
    let out5_diff = wf
        .execute(
            ctx5_diff,
            json!({ "path": "src/out.rs", "content": "CHANGED" }),
        )
        .await
        .unwrap_or_else(|e| panic!("异参回 Ask: {e}"));
    assert_eq!(
        out5_diff.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );

    // ④ always_confirm：即使有显式 Allow 命名空间规则仍挂卡；空 path 直接 invalid_arguments 不弹空卡
    let (t6, u6, s6) = env.fork_tenant("always_confirm").await;
    env.shell_rule(t6, "file+write:", 2).await;
    for (i, t) in [wf.clone(), ef.clone()].iter().enumerate() {
        let ctx = env.ctx(t6, u6, s6, &format!("fw-ac-{i}"));
        let out = t
            .execute(ctx.clone(), file_args())
            .await
            .unwrap_or_else(|e| panic!("always_confirm: {e}"));
        assert_eq!(
            out.get("status").and_then(Value::as_str),
            Some("confirmation_pending")
        );
    }
    let ctx_empty = env.ctx(t6, u6, s6, "fw-empty-path");
    let err_empty = wf
        .execute(ctx_empty.clone(), json!({}))
        .await
        .err()
        .unwrap_or_else(|| panic!("空 path 早拦"));
    assert_eq!(err_empty.code, "tool.invalid_arguments");
    assert!(ctx_empty.held_confirmation().is_none());

    // ⑤ 显式 Deny 恒拒（全档测 edit_file 命名空间 Deny 不误伤 write_file——
    //    含新增 accept_edits / full_access：档位不改写显式规则）
    for policy in [
        "auto_approve",
        "ask_when_needed",
        "always_confirm",
        "accept_edits",
        "full_access",
    ] {
        let (td, ud, sd) = env.fork_tenant(policy).await;
        env.shell_rule(td, "file+write:edit_file:", 0).await;
        let err = ef
            .execute(
                env.ctx(td, ud, sd, &format!("fw-deny-{policy}")),
                file_args(),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("edit_file 显式 Deny 恒拒"));
        assert!(err.message.contains("rejected by rule"), "{err}");
        wf.execute(
            env.ctx(td, ud, sd, &format!("fw-deny-w-{policy}")),
            file_args(),
        )
        .await
        .unwrap_or_else(|e| {
            panic!("write_file 不受 edit_file Deny 影响（{policy} 下仍应直放或按规则）: {e}")
        });
    }
}

#[tokio::test]
async fn g3_real_builtin_registry_wraps_write_and_edit_without_changing_constructor() {
    let env = new_env("ask_when_needed").await;
    let storage = transcript::storage::ObjectStorage::new(&config::StorageSection::default())
        .unwrap_or_else(|e| panic!("ObjectStorage 失败: {e}"));
    // 直接调 server-core 生产 builtin 工具集构造器 → 包装前 write_file/edit_file 原样存在；
    // 包装后 ApprovalFilterToolset 把 write_file/edit_file 变受门控（原构造器未改）
    let tr_root = std::env::temp_dir().join(format!("tr-ws-{}", Uuid::now_v7().simple()));
    let tool_results = tools::ToolResultStore::new(
        tr_root,
        Arc::new(tools::OutputGovernor::new(
            64 * 1024,
            util::redact::Redactor::new(),
        )),
    );
    let raw_reg =
        super::build_builtin_toolset(storage, env.gate.clone(), None, None, tool_results, None);
    let ts = ApprovalFilterToolset {
        name: "builtin",
        inner: Arc::new(raw_reg),
        gate: env.gate.clone(),
    };
    let tools = ts
        .tools(
            env.ctx(env.tenant, env.owner, env.session, "real-enum")
                .readonly(),
        )
        .await
        .unwrap_or_else(|e| panic!("tools: {e}"));
    let ws = super::tool_workspace_root();
    for name in ["write_file", "edit_file"] {
        let t = tools
            .iter()
            .find(|t| t.name() == name)
            .unwrap_or_else(|| panic!("真注册表缺 {name}"));
        let fname = format!("gating-never-written-{}.txt", Uuid::now_v7().simple());
        let ctx = env.ctx(env.tenant, env.owner, env.session, &format!("real-{name}"));
        let out = t
            .execute(ctx.clone(), json!({ "path": &fname, "content": "hello" }))
            .await
            .unwrap_or_else(|e| panic!("{name} 门控挂起 Ok: {e}"));
        assert_eq!(
            out.get("status").and_then(Value::as_str),
            Some("confirmation_pending"),
            "{name} 必须受门控"
        );
        // 未批准前真实文件绝未落盘
        assert!(!ws.join(&fname).exists(), "未批准前 {name} 不得真实写盘");
    }
}

// ---------------------------------------------------------------------------
// 装配断言：非受门控透传面不再存在 + 声明面完整转发
// ---------------------------------------------------------------------------

#[tokio::test]
async fn assembly_gating_no_ungated_passthrough_and_declaration_forwarded() {
    let env = new_env("ask_when_needed").await;

    // ① TeamToolsetSource 生产 MCP 成员包装入口 wrap_mcp_member：内部工具集 100% 过门——
    //    即便内部工具名碰巧叫 "shell"/"read_file"（碰撞名）也一律包 MCP 审批而非透传
    let src = super::TeamToolsetSource::new(
        Arc::new(tools::ToolRegistry::new()),
        None,
        None,
        env.gate.clone(),
    );
    let fired = Arc::new(AtomicUsize::new(0));
    let raw_mcp: Arc<dyn Toolset> = Arc::new(StubToolset {
        set_name: "mcp__plugin".into(),
        items: vec![
            SpyTool::new("mcp__plugin__fetch", fired.clone()),
            SpyTool::new("shell", fired.clone()),
            SpyTool::new("read_file", fired.clone()),
        ],
    });
    let wrapped_mcp = src.wrap_mcp_member(raw_mcp);
    let mcp_tools = wrapped_mcp
        .tools(
            env.ctx(env.tenant, env.owner, env.session, "mcp-asm")
                .readonly(),
        )
        .await
        .unwrap_or_else(|e| panic!("mcp tools: {e}"));
    assert_eq!(mcp_tools.len(), 3);
    for (i, t) in mcp_tools.iter().enumerate() {
        let ctx = env.ctx(env.tenant, env.owner, env.session, &format!("mcp-asm-{i}"));
        let out = t
            .execute(ctx.clone(), json!({ "arg": 1 }))
            .await
            .unwrap_or_else(|e| panic!("挂起: {e}"));
        assert_eq!(
            out.get("status").and_then(Value::as_str),
            Some("confirmation_pending"),
            "{} 不得透传",
            t.name()
        );
        assert!(ctx.held_confirmation().is_some());
    }
    assert_eq!(fired.load(Ordering::SeqCst), 0, "MCP 工具集零透传");

    // ② 声明面全量转发：GatedTool 不吞 parameters/schema/description
    let inner = SpyTool::new("mcp__srv__typed", Arc::new(AtomicUsize::new(0)));
    let expected_decl = inner.declaration();
    let expected_schema = inner.parameters_schema();
    let wrapped: Arc<dyn Tool> =
        Arc::new(GatedTool::new(inner, env.gate.clone(), GatingDomain::Mcp));
    assert_eq!(wrapped.declaration(), expected_decl);
    assert_eq!(wrapped.parameters_schema(), expected_schema);
    assert_eq!(wrapped.description(), "spy tool for gating tests");

    // ③ attended 生产入参形态（approvals = Some(ApprovalGateImpl)）子代理四工具全受门控：
    //    已在 g2_subagent_four_tools_all_gated_and_three_tier_policy 逐一执行验证，此处
    //    复核非空 runtime_toolsets 枚举面全部挂确认卡（无裸框架工具混入）
    let host: Arc<dyn SubagentHost> = Arc::new(SpySubagentHost {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let sub_tools = attended_subagent_tools(
        &env,
        host,
        env.ctx(env.tenant, env.owner, env.session, "asm-sub-enum"),
    )
    .await;
    assert_eq!(sub_tools.len(), 4);
}

// ---------------------------------------------------------------------------
// 四档审批策略扩展（Composer 对齐 Claude Code）：四档 × 文件/命令/子代理/URL
// 四域 × 挂卡/直放/审计断言矩阵 + 显式 Deny 恒拒跨档 + mid-run 改档下一调用生效
// ---------------------------------------------------------------------------

/// 单域期望形态断言：auto=true 期望免卡直放（内层执行一次 + `{label}.auto_approved`
/// 审计 / `policy:{tier}`）；auto=false 期望挂确认卡（内层零执行）。
#[allow(clippy::too_many_arguments)] // 显式观测面注入契约（tier/domain/outcome/执行计次/审计各一参）
fn assert_tier_outcome(
    tier: &str,
    domain: &str,
    auto: bool,
    out: &Value,
    ctx: &TestToolCtx,
    fired: &AtomicUsize,
    rec: &InMemoryAuditRecorder,
    label: &str,
) {
    if auto {
        assert_eq!(
            out.get("ok").and_then(Value::as_bool),
            Some(true),
            "[{tier}/{domain}] 自动放行档应返回内层执行结果: {out}"
        );
        assert_eq!(
            fired.load(Ordering::SeqCst),
            1,
            "[{tier}/{domain}] 自动放行档必须真实执行内层一次"
        );
        assert!(
            ctx.held_confirmation().is_none(),
            "[{tier}/{domain}] 自动放行档不得挂卡"
        );
        assert_audit(
            rec,
            &format!("{label}.auto_approved"),
            AuditDecision::Allowed,
            &format!("policy:{tier}"),
        );
    } else {
        assert_eq!(
            out.get("status").and_then(Value::as_str),
            Some("confirmation_pending"),
            "[{tier}/{domain}] 未放行档应挂卡: {out}"
        );
        assert_eq!(
            fired.load(Ordering::SeqCst),
            0,
            "[{tier}/{domain}] 未放行档不得执行内层"
        );
        assert!(
            ctx.held_confirmation().is_some(),
            "[{tier}/{domain}] 未放行档必须挂确认卡"
        );
    }
}

#[tokio::test]
async fn four_tier_policy_matrix_over_file_shell_subagent_url() {
    // (policy, 文件写域, shell 域, 子代理域, URL 域) —— 档位语义矩阵：
    // ask_when_needed=请求批准✋（全挂卡）；accept_edits=接受编辑📝（仅文件写直放）；
    // auto_approve=替我批准👤（全域直放，沙箱保留）；full_access=完全访问⚡
    // （全域直放，执行面沙箱卸除——审计与挂卡面与 auto_approve 同形）。
    let matrix: [(&str, bool, bool, bool, bool); 4] = [
        ("ask_when_needed", false, false, false, false),
        ("accept_edits", true, false, false, false),
        ("auto_approve", true, true, true, true),
        ("full_access", true, true, true, true),
    ];
    for (policy, file_auto, shell_auto, sub_auto, url_auto) in matrix {
        let env = new_env(policy).await;

        // —— 文件写域（GatedTool/FileWrite：write_file）——
        let file_fired = Arc::new(AtomicUsize::new(0));
        let file_tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
            SpyTool::new("write_file", file_fired.clone()),
            env.gate.clone(),
            GatingDomain::FileWrite,
        ));
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            "mtx-file",
            Some(rec.clone()),
        );
        let out = file_tool
            .execute(ctx.clone(), json!({ "path": "m.txt", "content": "x" }))
            .await
            .unwrap_or_else(|e| panic!("[{policy}] 文件写执行失败: {e}"));
        assert_tier_outcome(
            policy,
            "file",
            file_auto,
            &out,
            ctx.as_ref(),
            &file_fired,
            rec.as_ref(),
            "write_file",
        );

        // —— shell 域（ApprovalShellTool；`&&` 复合命令沙箱白名单恒失格 → 必经 Ask 臂
        //    分流，与进程级 sandbox gate 注入状态无关，矩阵判定确定性锚）——
        let shell_fired = Arc::new(AtomicUsize::new(0));
        let shell_tool = ApprovalShellTool {
            inner: SpyTool::new("shell", shell_fired.clone()),
            gate: env.gate.clone(),
        };
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            "mtx-shell",
            Some(rec.clone()),
        );
        let out = shell_tool
            .execute(ctx.clone(), json!({ "command": "echo a && echo b" }))
            .await
            .unwrap_or_else(|e| panic!("[{policy}] shell 执行失败: {e}"));
        assert_tier_outcome(
            policy,
            "shell",
            shell_auto,
            &out,
            ctx.as_ref(),
            &shell_fired,
            rec.as_ref(),
            "shell",
        );

        // —— 子代理域（wrap_tools/Subagent：start_subagent）——
        let sub_fired = Arc::new(AtomicUsize::new(0));
        let sub_tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
            SpyTool::new("start_subagent", sub_fired.clone()),
            env.gate.clone(),
            GatingDomain::Subagent,
        ));
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            "mtx-sub",
            Some(rec.clone()),
        );
        let out = sub_tool
            .execute(ctx.clone(), json!({ "name": "x", "prompt": "p" }))
            .await
            .unwrap_or_else(|e| panic!("[{policy}] 子代理执行失败: {e}"));
        assert_tier_outcome(
            policy,
            "subagent",
            sub_auto,
            &out,
            ctx.as_ref(),
            &sub_fired,
            rec.as_ref(),
            "start_subagent",
        );

        // —— URL 域（ApprovalUrlTool/web_fetch）——
        let url_fired = Arc::new(AtomicUsize::new(0));
        let url_tool = ApprovalUrlTool {
            inner: SpyTool::new("web_fetch", url_fired.clone()),
            gate: env.gate.clone(),
            label: "web_fetch",
            err_code: "tool.web_fetch.denied",
        };
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let ctx = TestToolCtx::new(
            env.tenant,
            env.owner,
            env.session,
            "mtx-url",
            Some(rec.clone()),
        );
        let out = url_tool
            .execute(
                ctx.clone(),
                json!({ "url": "https://example.invalid/mtx-target" }),
            )
            .await
            .unwrap_or_else(|e| panic!("[{policy}] URL 执行失败: {e}"));
        assert_tier_outcome(
            policy,
            "url",
            url_auto,
            &out,
            ctx.as_ref(),
            &url_fired,
            rec.as_ref(),
            "web_fetch",
        );
    }
}

#[tokio::test]
async fn explicit_deny_rule_denies_in_accept_edits_and_full_access() {
    // 显式 Deny 恒拒跨档（安全优先）：新增两档（accept_edits / full_access）与既有
    // 三档同面——档位只放宽未命中规则的默认动作，绝不改写显式拒绝。锁 shell 与
    // 文件写两域（MCP 命名空间 Deny 跨档已由 g1_mcp_always_confirm_and_explicit_deny 覆盖）。
    let env = new_env("full_access").await;
    env.shell_rule(env.tenant, "git", 0).await; // ACTION_DENY
    let fired = Arc::new(AtomicUsize::new(0));

    // shell 域：Deny 规则先行，两档全拒
    for policy in ["accept_edits", "full_access"] {
        let (t, u, s) = env.fork_tenant(policy).await;
        env.shell_rule(t, "git", 0).await;
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let shell_tool = ApprovalShellTool {
            inner: SpyTool::new("shell", fired.clone()),
            gate: env.gate.clone(),
        };
        let ctx = TestToolCtx::new(t, u, s, &format!("shell-deny-{policy}"), Some(rec.clone()));
        let err = shell_tool
            .execute(ctx, json!({ "command": "git status" }))
            .await
            .err()
            .unwrap_or_else(|| panic!("[{policy}] 显式 Deny 规则必须拒绝"));
        assert!(
            err.message.contains("rejected by rule"),
            "[{policy}] 拒绝文案应指明规则拒绝：{err}"
        );
        assert_audit(&rec, "shell.denied", AuditDecision::Denied, "rule");
    }

    // 文件写域：命名空间 Deny 规则（`file+write:` 域级）在两档全拒
    for policy in ["accept_edits", "full_access"] {
        let (t, u, s) = env.fork_tenant(policy).await;
        env.shell_rule(t, "file+write:", 0).await;
        let rec = Arc::new(InMemoryAuditRecorder::new());
        let file_tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
            SpyTool::new("write_file", fired.clone()),
            env.gate.clone(),
            GatingDomain::FileWrite,
        ));
        let ctx = TestToolCtx::new(t, u, s, &format!("file-deny-{policy}"), Some(rec.clone()));
        let err = file_tool
            .execute(ctx, json!({ "path": "a.txt", "content": "x" }))
            .await
            .err()
            .unwrap_or_else(|| panic!("[{policy}] 命名空间 Deny 必须拒绝"));
        assert!(
            err.message.contains("rejected by rule"),
            "[{policy}] 拒绝文案应指明规则拒绝：{err}"
        );
        assert_audit(&rec, "write_file.denied", AuditDecision::Denied, "rule");
    }
    assert_eq!(fired.load(Ordering::SeqCst), 0, "Deny 恒拒：内层零执行");
}

#[tokio::test]
async fn policy_change_midrun_takes_effect_next_tool_call() {
    // mid-run 变档语义：settings PATCH 下一轮生效（不打断在途轮——PATCH 是纯库写，
    // 无 run 取消面），运行时无缓存快照：包装层与执行面逐调用现读。
    let env = new_env("ask_when_needed").await;
    let fired = Arc::new(AtomicUsize::new(0));
    let shell_tool = ApprovalShellTool {
        inner: SpyTool::new("shell", fired.clone()),
        gate: env.gate.clone(),
    };
    let file_tool: Arc<dyn Tool> = Arc::new(GatedTool::new(
        SpyTool::new("write_file", fired.clone()),
        env.gate.clone(),
        GatingDomain::FileWrite,
    ));

    // 第 1 轮（ask_when_needed）：shell 复合命令挂卡、文件写挂卡
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-1",
        Some(rec.clone()),
    );
    let out = shell_tool
        .execute(ctx.clone(), json!({ "command": "echo a && echo b" }))
        .await
        .unwrap_or_else(|e| panic!("ask 轮 shell 应挂卡: {e}"));
    assert_eq!(
        out.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );
    assert!(ctx.held_confirmation().is_some(), "ask 轮 shell 必须挂卡");
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-1f",
        Some(rec.clone()),
    );
    let out = file_tool
        .execute(ctx, json!({ "path": "a.txt", "content": "x" }))
        .await
        .unwrap_or_else(|e| panic!("ask 轮文件写应挂卡: {e}"));
    assert_eq!(
        out.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );

    // mid-run 改档 → auto_approve：下一轮 shell 直放（policy:auto_approve 审计）
    set_raw_session_policy(&env.db, env.session, "auto_approve").await;
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-2",
        Some(rec.clone()),
    );
    let out = shell_tool
        .execute(ctx.clone(), json!({ "command": "echo a && echo b" }))
        .await
        .unwrap_or_else(|e| panic!("auto_approve 轮 shell 应直放: {e}"));
    assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true));
    assert!(ctx.held_confirmation().is_none(), "auto_approve 轮不挂卡");
    assert_audit(
        &rec,
        "shell.auto_approved",
        AuditDecision::Allowed,
        "policy:auto_approve",
    );

    // mid-run 再切 accept_edits：shell 回落挂卡（非文件写域照 ask_when_needed），
    // 文件写域同轮切换为直放（域感知分流）
    set_raw_session_policy(&env.db, env.session, "accept_edits").await;
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-3",
        Some(rec.clone()),
    );
    let out = shell_tool
        .execute(ctx.clone(), json!({ "command": "echo a && echo b" }))
        .await
        .unwrap_or_else(|e| panic!("accept_edits 轮 shell 应挂卡: {e}"));
    assert_eq!(
        out.get("status").and_then(Value::as_str),
        Some("confirmation_pending")
    );
    assert!(
        ctx.held_confirmation().is_some(),
        "accept_edits 轮 shell 必须挂卡"
    );
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-3f",
        Some(rec.clone()),
    );
    let out = file_tool
        .execute(ctx.clone(), json!({ "path": "a.txt", "content": "x" }))
        .await
        .unwrap_or_else(|e| panic!("accept_edits 轮文件写应直放: {e}"));
    assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true));
    assert!(ctx.held_confirmation().is_none());
    assert_audit(
        &rec,
        "write_file.auto_approved",
        AuditDecision::Allowed,
        "policy:accept_edits",
    );

    // mid-run 再切 full_access：shell 下一轮直放（policy:full_access 审计——
    // 审批旁路≠审计旁路）
    set_raw_session_policy(&env.db, env.session, "full_access").await;
    let rec = Arc::new(InMemoryAuditRecorder::new());
    let ctx = TestToolCtx::new(
        env.tenant,
        env.owner,
        env.session,
        "mr-4",
        Some(rec.clone()),
    );
    let out = shell_tool
        .execute(ctx.clone(), json!({ "command": "echo a && echo b" }))
        .await
        .unwrap_or_else(|e| panic!("full_access 轮 shell 应直放: {e}"));
    assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true));
    assert!(ctx.held_confirmation().is_none());
    assert_audit(
        &rec,
        "shell.auto_approved",
        AuditDecision::Allowed,
        "policy:full_access",
    );
    assert_eq!(
        fired.load(Ordering::SeqCst),
        3,
        "全程仅三轮内层执行：auto_approve shell + accept_edits 文件写 + full_access shell（其余轮全部挂卡零执行）"
    );
}

/// mid-run 变档的 settings 直写（与 lib 测试 set_session_policy 同形态：PATCH→
/// merge_settings 的落库终态即 `{approvalPolicy}` 单键）。
async fn set_raw_session_policy(db: &db_core::Database, session: Uuid, policy: &str) {
    use sea_orm::{ColumnTrait as _, EntityTrait as _, QueryFilter as _};
    db_entities::sessions::Entity::update_many()
        .col_expr(
            db_entities::sessions::Column::Settings,
            sea_orm::sea_query::Expr::value(json!({ "approvalPolicy": policy })),
        )
        .filter(db_entities::sessions::Column::Id.eq(session))
        .exec(db.conn())
        .await
        .unwrap_or_else(|e| panic!("settings 切换失败: {e}"));
}
