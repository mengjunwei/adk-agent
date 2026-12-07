//! AgentService 的依赖注入面与对外输入契约（计划 4/5/6 消费）。
use std::sync::Arc;
use std::time::Duration;

use attachments::{AttachmentInput, AttachmentNormalizer};
use lease::{LeaseGuard, LeaseStore};
use llm::ModelResolver;
use session_store::DbSessionService;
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

/// 会话互斥窄接口（进程内 DashMap 视图 + lease；L4 可换分布式实现）。
#[async_trait::async_trait]
pub trait SessionLease: Send + Sync {
    /// 取得会话租约；已被占用返回 None（调用方归 4002 会话冲突）。
    async fn acquire(
        &self,
        session_id: Uuid,
        owner: Uuid,
        ttl: Duration,
    ) -> AppResult<Option<LeaseGuard>>;
    async fn release(&self, guard: LeaseGuard) -> AppResult<()>;
    /// 是否被持有（lease::LeaseStore::is_held 为异步读池，trait 同步化为 async）。
    async fn is_held(&self, session_id: Uuid) -> bool;
}

/// lease::LeaseStore 的默认实现（key = "session:{session_id}"）。
pub struct StoreSessionLease {
    store: Arc<LeaseStore>,
}

impl StoreSessionLease {
    pub fn new(store: Arc<LeaseStore>) -> Self {
        Self { store }
    }

    pub fn key(session_id: Uuid) -> String {
        format!("session:{session_id}")
    }
}

#[async_trait::async_trait]
impl SessionLease for StoreSessionLease {
    async fn acquire(
        &self,
        session_id: Uuid,
        owner: Uuid,
        ttl: Duration,
    ) -> AppResult<Option<LeaseGuard>> {
        self.store
            .acquire(&Self::key(session_id), &owner.to_string(), ttl)
            .await
    }

    async fn release(&self, guard: LeaseGuard) -> AppResult<()> {
        self.store.release(&guard).await
    }

    async fn is_held(&self, session_id: Uuid) -> bool {
        self.store.is_held(&Self::key(session_id)).await
    }
}

/// serve 装配输入（L4 server-core 组装）。
pub struct AgentDeps {
    pub db: db_core::Database,
    pub transcript: Arc<TranscriptStore>,
    pub sessions: Arc<DbSessionService>,
    pub resolver: Arc<ModelResolver>,
    /// 已含 builtin-tools 与 mcp 的聚合 Toolset
    pub tools: Arc<dyn adk_core::Toolset>,
    pub attachments: Arc<AttachmentNormalizer>,
    pub governor: Arc<OutputGovernor>,
    /// L3 approval::ApprovalGateImpl（可为 None：工具确认一律超时拒绝）
    pub approvals: Option<Arc<dyn ApprovalStore>>,
    pub leases: Arc<dyn SessionLease>,
    /// 审批等待超时
    pub approval_timeout: Duration,
    /// 动态窗口槽（best-practices §3.6）：assemble 写、get_context_remaining 读；
    /// None=未接线（工具不注册、预压缩退化为纯字符估算）
    pub window_slot: Option<crate::window::SharedWindowSlot>,
    /// 板域存储（二期 board P4）：Some 时 run 前 drain 板通知注入 user turn；
    /// None=board 域关闭（工具不注册、注入跳过）
    pub board: Option<Arc<board::BoardStore>>,
    /// 子代理宿主装配槽（subagent P3 Task 5，board 同款治理注释形态）：host 依赖
    /// run store（goal/subagent 装配段才连接），构造晚于 AgentService——一次性事后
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
    /// 治理审计挂点（对账裁定项二）：Some 时每轮 RunConfig.audit 接入——框架
    /// governed path 自动记录每次工具决定（Allowed/Denied/ApprovalRequired）与
    /// 审批决定（Approved/Rejected），经审计适配器落 audit_logs 表。None = 审计
    /// 旁路（audit feature 关闭/测试形态，行为不降级）。
    pub audit: Option<adk_core::audit_log::AuditTrail>,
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
