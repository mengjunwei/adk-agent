//! 子代理双链装配测试（subagent P3 Task 4）：attended 链 runtime_toolsets 注入 /
//! kill switch 零注入 / 框架四工具名单 / SubagentSnapshot 映射契约。
//! 断言形态纪律：panic! 宏 / unwrap_or_default，禁 unwrap/expect。
use std::sync::Arc;

use adk_core::{SubagentHost, SubagentLaunch, SubagentParent, SubagentRecord, SubagentStart};
use chrono::Utc;

/// 假宿主（装配面测试只验注册不验行为——五方法恒 refused 错误）。
struct FakeHost;

#[async_trait::async_trait]
impl SubagentHost for FakeHost {
    async fn start(&self, _start: SubagentStart) -> adk_core::Result<SubagentRecord> {
        Err(self.refuse())
    }
    async fn get(
        &self,
        _scope: &adk_core::SubagentScope,
        _id: &str,
    ) -> adk_core::Result<Option<SubagentRecord>> {
        Err(self.refuse())
    }
    async fn list(
        &self,
        _scope: &adk_core::SubagentScope,
    ) -> adk_core::Result<Vec<SubagentRecord>> {
        Err(self.refuse())
    }
    async fn send(
        &self,
        _scope: &adk_core::SubagentScope,
        _id: &str,
        _message: &str,
    ) -> adk_core::Result<adk_core::FollowUp> {
        Err(self.refuse())
    }
    async fn cancel(
        &self,
        _scope: &adk_core::SubagentScope,
        _id: &str,
    ) -> adk_core::Result<SubagentRecord> {
        Err(self.refuse())
    }
}

impl FakeHost {
    fn refuse(&self) -> adk_core::AdkError {
        adk_core::AdkError::new(
            adk_core::ErrorComponent::Agent,
            adk_core::ErrorCategory::Internal,
            "test.fake_host",
            "fake host refuses",
        )
    }
}

/// 框架四工具名单（start_subagent/subagent_status/message_subagent/cancel_subagent
/// ——名称以 SubagentTools::tools() 实际产出为准，本测试锁定四工具齐且语义名在位）。
#[tokio::test]
async fn subagent_tools_expose_four_tools() {
    let tools = adk_agent::subagents::SubagentTools::new(Arc::new(FakeHost)).tools();
    assert_eq!(tools.len(), 4, "SubagentTools 应产出四工具");
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    for expected in [
        "start_subagent",
        "subagent_status",
        "message_subagent",
        "cancel_subagent",
    ] {
        assert!(
            names.iter().any(|n| n.contains(expected)),
            "四工具名应含 {expected}，实际 {names:?}"
        );
    }
}

/// attended 链：push_subagent_toolsets(Some) → runtime_toolsets 含 "subagent"
/// registry；kill switch（None）→ 零注入。
#[test]
fn attended_chain_injection_and_kill_switch() {
    let host: Arc<dyn SubagentHost> = Arc::new(FakeHost);

    // Some：注入一个 named toolset（纯注入测试无审批门参数 → None；生产传 AgentDeps.approvals，
    // 策略门包装由 gating_tests 覆盖）
    let mut rc = adk_core::RunConfig::default();
    agent::service::push_subagent_toolsets(&mut rc, Some(host), None);
    assert_eq!(rc.runtime_toolsets.len(), 1, "Some 应注入恰一个 toolset");
    assert_eq!(
        rc.runtime_toolsets[0].toolset().name(),
        "subagent",
        "registry 名应为 subagent"
    );

    // None：kill switch 零注入
    let mut rc = adk_core::RunConfig::default();
    agent::service::push_subagent_toolsets(&mut rc, None, None);
    assert!(rc.runtime_toolsets.is_empty(), "None 不得注入任何 toolset");
}

/// from_runs 真实构造路径样本：launch + 首轮/latest 两 run（latest Completed 带
/// 超长 result 文本——验证映射 clip 截断）。
fn record_from_runs() -> (SubagentLaunch, SubagentRecord) {
    let now = Utc::now();
    let launch = SubagentLaunch::new(
        "sub-1",
        "researcher",
        "goal",
        SubagentParent::new("app", "user-1", "parent-s", "root"),
        "调研",
    );
    let mk_run = |run_id: &str, text: &str| {
        let mut run = adk_core::RunRecord::queued(
            run_id,
            adk_core::NewRun::new(
                "tasks",
                "app",
                "user-1",
                "goal",
                serde_json::json!({ "text": text, "source": "subagent" }),
            )
            .with_session_id(launch.session_id()),
            now,
        );
        run.state = adk_core::RunState::Completed;
        run.result = Some(serde_json::json!({ "text": "x".repeat(4096) }));
        run
    };
    let runs = vec![mk_run("run-1", "首轮"), mk_run("run-2", "续轮")];
    let record = SubagentRecord::from_runs(&launch, &runs)
        .unwrap_or_else(|| panic!("from_runs 应产出记录（两轮在位）"));
    (launch, record)
}

/// SubagentSnapshot 映射契约：字段一一对应 + result 1024B clip + 时间 RFC3339 +
/// notifyParent/parentSessionId 取自 launch（SubagentRecord 无此二源）。映射函数
/// 单一源落 http-api routes::subagents（Task 5 移入——REST 回读与 BusSubagentSink
/// 同源消费），server-core 经依赖方向合法引用。
#[test]
fn subagent_snapshot_maps_record_and_launch() {
    let (launch, record) = record_from_runs();
    let snap = http_api::routes::subagents::subagent_snapshot(&record, &launch, None);
    assert_eq!(snap.id, "sub-1");
    assert_eq!(snap.name, "researcher");
    assert_eq!(snap.agent, "goal", "agent 字段取 target 记录值");
    assert_eq!(snap.status, "completed", "七态 as_str 串");
    assert_eq!(snap.session_id, "subagent-sub-1");
    assert_eq!(snap.parent_session_id, "parent-s", "取自 launch.parent");
    assert_eq!(snap.depth, 1);
    assert_eq!(snap.runs, 2);
    assert!(
        snap.notify_parent,
        "取自 launch（SubagentLaunch::new 默认回报）"
    );
    // 1024B clip：4096 字符结果被截断
    let len = snap
        .result_preview
        .as_ref()
        .map(|p| p.chars().count())
        .unwrap_or_default();
    assert!(
        len > 0 && len <= 1100,
        "result 应经 clip 截断（>0 且 ≤1100），实际 {len}"
    );
    assert_eq!(snap.error_preview, None);
}
