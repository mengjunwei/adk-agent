//! AgentService 的依赖注入面与对外输入契约（计划 4/5/6 消费）。
//! P4 起 legacy attended 执行面已退役：`SessionLease` guard / `SessionStartCrossGuard`
//! 跨链栅栏 / `attended_runs` 镜像面随之删除——执行互斥唯一事实源是 `adk_runs` 的
//! `concurrency_key` + 租约 epoch fencing；`lease_store` 仅供 native 会话写短锁
//!（`native-tx-write:{id}`）使用。
use std::sync::Arc;
use std::time::Duration;

use attachments::{AttachmentInput, AttachmentNormalizer};
use llm::ModelResolver;
use session::DbSessionService;
use tools::{ApprovalStore, OutputGovernor};
use transcript::TranscriptStore;
use util::AppResult;
use uuid::Uuid;

/// 子代理宿主装配槽（subagent P3 Task 5）：内部 `Arc<OnceLock>` 的单向一次性注入
/// 通道——`set` 首次成功后不可覆盖（重复注入显式 Err，装配序列错误不静默吞），
/// `get` 即 Option 语义（None = kill switch/未装配，run 装配零工具注入）。
/// Clone 共享同一槽（AgentDeps 与 DomainServices 各持句柄，装配段写入对全部
/// 读者可见）。
#[derive(Clone)]
pub struct SubagentSlot(Arc<std::sync::OnceLock<Arc<dyn adk_core::SubagentHost>>>);

impl SubagentSlot {
    /// 空槽（build_domain_services 构造 AgentDeps 时注入；装配段后置 set）。
    pub fn empty() -> Self {
        Self(Arc::new(std::sync::OnceLock::new()))
    }

    /// 装配段一次性注入宿主；槽已满时原样返回宿主（装配序列错误显式暴露）。
    pub fn set(
        &self,
        host: Arc<dyn adk_core::SubagentHost>,
    ) -> Result<(), Arc<dyn adk_core::SubagentHost>> {
        self.0.set(host)
    }

    /// 读取宿主（run 装配段每次 run 消费；None = 域关闭零注入）。
    pub fn get(&self) -> Option<Arc<dyn adk_core::SubagentHost>> {
        self.0.get().cloned()
    }
}

/// serve 装配输入（L4 server-core 组装）。
///
/// P4 退役说明：原 `leases: Arc<dyn SessionLease>`（会话互斥 guard 桥）、
/// `native_cross_guard`（H-1 跨链反向栅栏）、`lease_ttl`（guard TTL）与
/// `attended_runs`（`AttendedDurable` 镜像面）已随 legacy attended 执行面删除——
/// 执行互斥由 `adk_runs.concurrency_key` + 租约 epoch fencing 唯一承担；仅存
/// `lease_store` 供 native 会话写短锁独立命名空间（`native-tx-write:{id}`）取底层
/// 框架 `LeaseStore`（None = 测试形态回退进程内 per-session 互斥）。
pub struct AgentDeps {
    pub db: db_core::Database,
    pub transcript: Arc<TranscriptStore>,
    pub sessions: Arc<DbSessionService>,
    pub resolver: Arc<ModelResolver>,
    /// 工具集源（组织基座 Task 3.1）：run 按会话的 (team_id, tenant_id) 解析当轮
    /// 工具集——单一静态工具集节点用 [`StaticToolset`] 包装；按团队装配（MCP +
    /// skill）的节点由 server-core 提供 `TeamToolsetSource`（Task 3.2）。
    pub tools: Arc<dyn ToolsetSource>,
    pub attachments: Arc<AttachmentNormalizer>,
    pub governor: Arc<OutputGovernor>,
    /// L3 approval::ApprovalGateImpl（可为 None：工具确认一律超时拒绝）
    pub approvals: Option<Arc<dyn ApprovalStore>>,
    /// native 会话写短锁的底层框架 `LeaseStore`（`native-tx-write:{id}` 命名空间，
    /// 保护 `MAX(ordinal)` 分配；M-P1-2）。None = 纯测试 mock 回退进程内 per-session
    /// tokio Mutex（不触碰任何租约行）。**绝不**复用 `session:{id}` 键——跨链准入
    /// guard 域已随 P4 退役，该键不再有任何写入方。
    pub lease_store: Option<Arc<dyn adk_core::LeaseStore>>,
    /// 审批等待超时
    pub approval_timeout: Duration,
    /// 动态窗口槽（best-practices §3.6）：assemble 写、get_context_remaining 读；
    /// None=未接线（工具不注册、预压缩退化为纯字符估算）
    pub window_slot: Option<crate::window::SharedWindowSlot>,
    /// 板域存储（二期 board P4）：Some 时 run 前 drain 板通知注入 user turn；
    /// None=board 域关闭（工具不注册、注入跳过）
    pub board: Option<Arc<board::BoardStore>>,
    /// 子代理宿主装配槽（subagent P3 Task 5，board 同款治理注释形态）：host 依赖
    /// run store（goal/subagent 装配段才连接），构造晚于 AgentDeps——一次性事后
    /// 注入通道（board `set_dispatch_hook` 先例语义）。装配段 `set` 后 assemble 段
    /// 经 `SubagentTools` 四工具注入 runtime_toolsets（governed path 自动——确认门
    /// 可对 start_subagent 要求审批，审计/预算 carve/from_tool_context 全自动）；
    /// 槽空（kill switch `enabled=false`/未装配）= 两链零注入。
    pub subagent: Arc<SubagentSlot>,
    /// 无人值守 run store（goal P1 Task 5）：attended 在线路径恒 None（语义不变）；
    /// 装配 Some 时 build_runner 挂 durable_run_store——Runner::interrupt 直通
    /// request_cancel 该会话未完结 durable runs（adk-runner runner.rs:3027），
    /// 在线用户 cancel 即可打断无人值守轮。Task 9 server-core 装配传真值。
    pub durable_runs: Option<Arc<dyn adk_core::DurableRunStore>>,
    /// 记忆后端（`[memory]` 域，memory 装配模块构造）：Some 时 assemble 段每 run
    /// 经 `MemoryServiceAdapter` 构造期绑定租户/属主身份（memory_identity 隔离
    /// 映射 V1）挂入 Runner；None=`enabled=false` 零泄漏缺省（Runner 不挂
    /// memory_service，工具面无记忆能力）。
    pub memory: Option<Arc<dyn adk_memory::MemoryService>>,
    /// 治理审计挂点（对账裁定项二）：Some 时每轮 RunConfig.audit 接入——框架
    /// governed path 自动记录每次工具决定（Allowed/Denied/ApprovalRequired）与
    /// 审批决定（Approved/Rejected），经审计适配器落 audit_logs 表。None = 审计
    /// 旁路（audit feature 关闭/测试形态，行为不降级）。
    pub audit: Option<adk_core::audit_log::AuditTrail>,
    /// run 工作区钩子（item229 P1 worktree 基座）：Some 时 run_attempt 装配段
    /// acquire 三态、终态收尾 finish 七步、退出释放在飞计数（实现方在 server-core
    /// workspace glue——契约见 [`crate::workspace_hook::RunWorkspace`]）。恒启用
    /// 域的装配必传；None = 测试形态/未装配直通（零行为，工具面回落固定根）。
    pub workspace: Option<std::sync::Arc<dyn crate::workspace_hook::RunWorkspace>>,
}

impl AgentDeps {
    /// 落库便捷入口（transcript 批量接口的单条包装）。
    pub async fn transcript_append(
        &self,
        session_id: Uuid,
        row: transcript::NewSessionEvent,
    ) -> AppResult<()> {
        self.transcript.append(session_id, &mut vec![row]).await
    }
}

/// 一次 run 的工具集装配产物：聚合工具集 + skill 渐进披露指令块字符数
/// （容量面板 skills 桶测量值；skill 域关闭/装载失败 = 0）。
pub struct TeamTools {
    pub toolset: Arc<dyn adk_core::Toolset>,
    pub skill_prompt_chars: u64,
}

/// 工具集源（组织基座 Task 3.1）：按 run 的团队归属解析当轮工具集。返回 Arc
/// （TeamToolsetSource 缓存产物共享，Task 3.2）。
#[async_trait::async_trait]
pub trait ToolsetSource: Send + Sync {
    async fn tools_for(
        &self,
        team_id: Uuid,
        tenant_id: Uuid,
    ) -> AppResult<std::sync::Arc<TeamTools>>;
}

/// 单一静态工具集源（测试 / 无 mcp、skill 的节点）：所有团队返回同一聚合工具集
/// （行为与改造前的固化字段等价）。
pub struct StaticToolset {
    inner: TeamTools,
}

impl StaticToolset {
    pub fn new(toolset: Arc<dyn adk_core::Toolset>) -> Self {
        Self {
            inner: TeamTools {
                toolset,
                skill_prompt_chars: 0,
            },
        }
    }

    /// 带 skill 指令块字符数的静态源（skill 域装配成功的节点经 server-core 包装）。
    pub fn with_skill_prompt_chars(mut self, chars: u64) -> Self {
        self.inner.skill_prompt_chars = chars;
        self
    }
}

#[async_trait::async_trait]
impl ToolsetSource for StaticToolset {
    async fn tools_for(
        &self,
        _team_id: Uuid,
        _tenant_id: Uuid,
    ) -> AppResult<std::sync::Arc<TeamTools>> {
        Ok(std::sync::Arc::new(TeamTools {
            toolset: self.inner.toolset.clone(),
            skill_prompt_chars: self.inner.skill_prompt_chars,
        }))
    }
}

/// 一次 run 的输入（wire::RunRequest 的内核侧形态）。
#[derive(Debug, Clone)]
pub struct RunInput {
    pub run_id: String,
    pub trace_id: String,
    pub messages: Vec<wire::dto::RunMessage>,
    pub attachments: Vec<AttachmentInput>,
    pub model_override: Option<Uuid>,
    pub thinking: bool,
}
