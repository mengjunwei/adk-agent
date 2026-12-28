//! retry-reflect 反思注入行为测试（item193 一档采纳；真装配管线——build_agent/
//! build_runner 生产装配点 + MockLlm 脚本 + 探针工具，断言模型面函数回执）。
//!
//! 六用例锁定包语义 × 平台接线的交点：
//! 1. 成功路径不触发：工具成功结果原样透传（无 reflection 键，计数清零）；
//! 2. 失败路径按包语义重试：可重试类失败（Unavailable）改写为反思提示；
//! 3. 重试预算耗尽：max_retries=1 时第二次同参失败放行原错误（不再注入）；
//! 4. 拒绝类不触发（Forbidden 形态）：审批/门控 deny_err 形态保持原生脱敏回执；
//! 5. 拒绝类不触发（Unavailable+*.denied 形态）：server-core adk_tool_error_code
//!    产 Unavailable 非 Forbidden 且文案 `rejected by rule:` 不在 upstream 标记表
//!    ——评审 Medium 修复锁定：按 code 后缀判据放行，规则原因不泄漏到模型面；
//! 6. kill switch 关闭态（默认档）：同一失败脚本零改写——行为与未采纳一致。
use std::sync::Arc;
use std::time::Duration;

use adk_core::identity::{SessionId, UserId};
use adk_core::{
    Content, ErrorCategory, ErrorComponent, Llm, LlmRequest, LlmResponse, Part, RetryHint, Toolset,
};
use adk_session::SessionService as _;
use adk_session::inmemory::InMemorySessionService;
use adk_session::service::CreateRequest;
use futures::StreamExt;
use llm::test_support::MockLlm;

use agent::{
    AgentBuildContext, RetryReflectPluginHandle, build_agent, build_retry_reflect_plugin,
    build_runner,
};

const APP: &str = "rr-app";
const USER: &str = "tenant:u1";
const SESSION: &str = "rr-session";

/// 探针工具行为档。
#[derive(Clone, Copy)]
enum Probe {
    /// 成功（返回 `{"ok": true}`）。
    Succeed,
    /// 可重试上游失败（Unavailable——模型面走脱敏回执，插件应注入反思）。
    FailUnavailable,
    /// 平台拒绝类失败（Forbidden + should_retry=false，tools::gating deny_err 同款
    /// 形态——拒决感知包装必须放行）。
    FailForbidden,
    /// 规则拒绝的 Unavailable 形态（server-core `adk_tool_error_code` 同款，
    /// lib.rs:4084：`Unavailable` + `tool.shell.denied` 码 + `rejected by rule:`
    /// 文案——category 非拒绝、文案不在 upstream 标记表，唯 code 后缀可判）。
    FailRuleDenyUnavailable,
}

/// 探针工具（effect 只读——不进幂等台账，失败即单次执行后回执）。
struct ProbeTool(Probe);

#[async_trait::async_trait]
impl adk_core::Tool for ProbeTool {
    fn name(&self) -> &str {
        "flaky_probe"
    }

    fn description(&self) -> &str {
        "probe tool that fails on demand"
    }

    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        match self.0 {
            Probe::Succeed => Ok(serde_json::json!({ "ok": true })),
            Probe::FailUnavailable => Err(adk_core::AdkError::new(
                ErrorComponent::Tool,
                ErrorCategory::Unavailable,
                "tool.upstream_down",
                "upstream connection reset by peer",
            )),
            // 平台 deny_err 同款：Forbidden + should_retry=false（tools/src/gating.rs:240）
            Probe::FailForbidden => Err(adk_core::AdkError::new(
                ErrorComponent::Tool,
                ErrorCategory::Forbidden,
                "tool.shell.denied",
                "Tool 'flaky_probe' rejected by rule: egress blocked",
            )
            .with_retry(RetryHint {
                should_retry: false,
                ..RetryHint::default()
            })),
            // server-core adk_tool_error_code 同款（lib.rs:4084）：Unavailable + 历史码
            // + rule deny 文案（无 should_retry 覆写、文案不在 upstream 标记表）
            Probe::FailRuleDenyUnavailable => Err(adk_core::AdkError::new(
                ErrorComponent::Tool,
                ErrorCategory::Unavailable,
                "tool.shell.denied",
                "Shell command rejected by rule: egress blocked",
            )),
        }
    }
}

fn probe_toolset(probe: Probe) -> Arc<dyn Toolset> {
    let mut reg = tools::ToolRegistry::new().with_name("probe");
    reg.register(Arc::new(ProbeTool(probe)));
    Arc::new(reg)
}

fn make_ctx(llm: Arc<dyn Llm>, plugin: Option<RetryReflectPluginHandle>) -> AgentBuildContext {
    AgentBuildContext {
        thinking_effort: None,
        app_name: APP.into(),
        agent_name: "root".into(),
        instruction: "You are a capable AI assistant. Be precise, safe, and helpful.".into(),
        model: llm,
        tools: Arc::new(tools::ToolRegistry::new()), // 占位——run 侧用 probe_toolset
        max_iterations: 8,
        tool_timeout: Duration::from_secs(30),
        intra: None,
        events_compaction: None,
        context_compaction: None,
        summarizing_history_compactor: None,
        durable_runs: None,
        memory: None,
        retry_reflect: plugin,
        // item 186 交叉面字段补齐（本测试不涉视觉面：false/None 平凡档）
        vision: false,
        pre_model_guard: None,
    }
}

/// 生产装配走一轮 run：返回 MockLlm 录到的全部模型请求（断言函数回执面）。
async fn run_scripted(
    scripts: Vec<Vec<LlmResponse>>,
    probe: Probe,
    section: config::RetryReflectSection,
) -> Vec<LlmRequest> {
    let llm: Arc<MockLlm> = Arc::new(MockLlm::new("mock", scripts));
    let plugin =
        build_retry_reflect_plugin(&section).unwrap_or_else(|e| panic!("插件构造失败：{e}"));
    // build_agent 消费 ctx（不可 Clone），两段分别构造——compaction 档全 None 无漂移面
    let mut agent_ctx = make_ctx(llm.clone() as Arc<dyn Llm>, plugin);
    agent_ctx.tools = probe_toolset(probe);
    let agent = build_agent(agent_ctx)
        .await
        .unwrap_or_else(|e| panic!("build_agent 失败：{e}"));
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: APP.into(),
            user_id: USER.into(),
            session_id: Some(SESSION.into()),
            state: Default::default(),
        })
        .await
        .unwrap_or_else(|e| panic!("建会话：{e}"));
    let runner = build_runner(
        Arc::new(agent),
        sessions.clone() as Arc<dyn adk_session::SessionService>,
        make_ctx(llm.clone() as Arc<dyn Llm>, None),
    )
    .await
    .unwrap_or_else(|e| panic!("build_runner 失败：{e}"));

    let uid = UserId::try_from(USER).unwrap_or_else(|e| panic!("UserId：{e}"));
    let sid = SessionId::try_from(SESSION).unwrap_or_else(|e| panic!("SessionId：{e}"));
    let mut stream = runner
        .run(
            uid,
            sid,
            Content::new("user").with_text("call the probe tool"),
        )
        .await
        .unwrap_or_else(|e| panic!("run 发起：{e}"));
    let mut run_errors: Vec<String> = Vec::new();
    while let Some(ev) = stream.next().await {
        if let Err(e) = ev {
            run_errors.push(format!("{} {}", e.code, e.message));
        }
    }
    assert!(
        run_errors.is_empty(),
        "脚本化 run 不应硬失败（工具失败走回执面）：{run_errors:?}"
    );
    llm.recorded()
}

/// 提取一条模型请求里可见的全部工具函数回执（FunctionResponse.response 值）。
fn function_responses(req: &LlmRequest) -> Vec<&serde_json::Value> {
    req.contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(|p| match p {
            Part::FunctionResponse {
                function_response, ..
            } => Some(&function_response.response),
            _ => None,
        })
        .collect()
}

fn fc_turn() -> Vec<LlmResponse> {
    vec![LlmResponse::new(Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "flaky_probe".into(),
            args: serde_json::json!({ "query": "retry-me" }),
            id: Some("call-probe-1".into()),
            thought_signature: None,
        }],
    })]
}

fn done_turn() -> Vec<LlmResponse> {
    vec![LlmResponse::new(
        Content::new("model").with_text("finished"),
    )]
}

/// ① 成功路径不触发：工具结果原样透传，无 reflection 键。
#[tokio::test(flavor = "multi_thread")]
async fn success_path_passes_result_through_unmodified() {
    let requests = run_scripted(
        vec![fc_turn(), done_turn()],
        Probe::Succeed,
        config::RetryReflectSection {
            enabled: true,
            max_retries: 3,
        },
    )
    .await;
    assert_eq!(requests.len(), 2, "两轮模型调用（调用+收尾）");
    let responses = function_responses(&requests[1]);
    assert_eq!(responses.len(), 1, "第二轮可见一条函数回执");
    assert_eq!(
        responses[0],
        &serde_json::json!({ "ok": true }),
        "成功结果原样透传（不改写不包壳）"
    );
}

/// ② 失败路径按包语义重试：Unavailable 失败被改写为反思提示（含工具名与重试指引）。
#[tokio::test(flavor = "multi_thread")]
async fn failure_path_injects_reflection() {
    let requests = run_scripted(
        vec![fc_turn(), done_turn()],
        Probe::FailUnavailable,
        config::RetryReflectSection {
            enabled: true,
            max_retries: 3,
        },
    )
    .await;
    assert_eq!(requests.len(), 2, "两轮模型调用（调用+收尾）");
    let responses = function_responses(&requests[1]);
    assert_eq!(responses.len(), 1, "第二轮可见一条函数回执");
    let reflection = responses[0]
        .get("reflection")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("失败回执应为反思改写，实得：{responses:?}"));
    assert!(
        reflection.contains("RETRY GUIDANCE"),
        "反思提示带上游模板指引：{reflection}"
    );
    assert!(
        reflection.contains("flaky_probe"),
        "反思提示点名失败工具：{reflection}"
    );
    assert!(
        responses[0].get("error").is_none(),
        "反思改写替换错误回执（模型面只见反思）：{:?}",
        responses[0]
    );
}

/// ③ 重试预算耗尽：max_retries=1 时同参第二次失败放行原错误（不再注入）。
#[tokio::test(flavor = "multi_thread")]
async fn retry_budget_exhaustion_passes_error_through() {
    let requests = run_scripted(
        vec![fc_turn(), fc_turn(), done_turn()],
        Probe::FailUnavailable,
        config::RetryReflectSection {
            enabled: true,
            max_retries: 1,
        },
    )
    .await;
    assert_eq!(requests.len(), 3, "三轮模型调用（两次调用+收尾）");
    let first = function_responses(&requests[1]);
    assert_eq!(first.len(), 1);
    assert!(
        first[0].get("reflection").is_some(),
        "第一次失败注入反思：{first:?}"
    );
    // 第三轮请求的历史含两份回执（首轮反思 + 次轮放行）——判定面取最新一份
    let second = function_responses(&requests[2]);
    let second_latest = second.last().unwrap_or_else(|| panic!("第三轮应含回执"));
    assert!(
        second_latest.get("reflection").is_none(),
        "预算耗尽后放行原错误（不无限重试）：{second:?}"
    );
    assert!(
        second_latest.get("error").is_some(),
        "耗尽后模型面为脱敏错误回执：{second:?}"
    );
}

/// ④ 拒绝类不触发：Forbidden 拒绝（审批/门控 deny_err 形态）保持原生回执。
#[tokio::test(flavor = "multi_thread")]
async fn forbidden_denial_never_gets_reflection() {
    let requests = run_scripted(
        vec![fc_turn(), done_turn()],
        Probe::FailForbidden,
        config::RetryReflectSection {
            enabled: true,
            max_retries: 3,
        },
    )
    .await;
    assert_eq!(requests.len(), 2, "两轮模型调用（调用+收尾）");
    let responses = function_responses(&requests[1]);
    assert_eq!(responses.len(), 1);
    assert!(
        responses[0].get("reflection").is_none(),
        "拒绝类永不注入反思（重复必再拒）：{:?}",
        responses[0]
    );
    assert!(
        responses[0].get("error").is_some(),
        "拒绝面保持框架原生脱敏回执：{:?}",
        responses[0]
    );
}

/// ⑤ 规则拒绝 Unavailable 形态不触发（评审 Medium 修复锁定）：server-core
/// `adk_tool_error_code`（lib.rs:4084）产 Unavailable 非 Forbidden、文案
/// `rejected by rule:` 不在 upstream 标记表——修复前该形态被注入反思
///（≤max_retries 轮无效重试 + 规则原因泄漏模型面），修复后按 `*.denied`
/// code 后缀判据放行，保持原生脱敏回执。
#[tokio::test(flavor = "multi_thread")]
async fn rule_deny_unavailable_never_gets_reflection() {
    let requests = run_scripted(
        vec![fc_turn(), done_turn()],
        Probe::FailRuleDenyUnavailable,
        config::RetryReflectSection {
            enabled: true,
            max_retries: 3,
        },
    )
    .await;
    assert_eq!(requests.len(), 2, "两轮模型调用（调用+收尾）");
    let responses = function_responses(&requests[1]);
    assert_eq!(responses.len(), 1);
    assert!(
        responses[0].get("reflection").is_none(),
        "Unavailable 形态规则拒绝永不注入反思（code 后缀判据放行）：{:?}",
        responses[0]
    );
    assert!(
        responses[0].get("error").is_some(),
        "保持框架原生脱敏回执（规则原因不出模型面）：{:?}",
        responses[0]
    );
}

/// ⑥ kill switch 关闭态（默认档）：同一失败脚本零改写——行为与未采纳一致。
#[tokio::test(flavor = "multi_thread")]
async fn disabled_section_keeps_native_error_response() {
    let requests = run_scripted(
        vec![fc_turn(), done_turn()],
        Probe::FailUnavailable,
        config::RetryReflectSection::default(),
    )
    .await;
    assert_eq!(requests.len(), 2);
    let responses = function_responses(&requests[1]);
    assert_eq!(responses.len(), 1);
    assert!(
        responses[0].get("reflection").is_none() && responses[0].get("error").is_some(),
        "关闭态模型面为原生脱敏错误回执：{:?}",
        responses[0]
    );
}
