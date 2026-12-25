//! AgentService 的依赖注入面与对外输入契约（计划 4/5/6 消费）。
use std::sync::Arc;
use std::time::Duration;

use attachments::{AttachmentInput, AttachmentNormalizer};
use llm::ModelResolver;
use session_store::DbSessionService;
use tools::{ApprovalStore, OutputGovernor};
use transcript::TranscriptStore;
use util::{AppError, AppResult};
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

/// 会话租约凭据（agent 窄类型，解耦框架 `adk_core::lease::Lease`）：
/// `generation` 语义对齐框架 epoch（fencing token——旧持有者凭据在易主/释放后
/// 必然失配；框架 `Lease.epoch` 为 u64，此处 i64 镜像，来源即 u64 授予值恒非负）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLeaseGuard {
    pub session_id: Uuid,
    pub owner: Uuid,
    pub generation: i64,
}

/// 跨链启动互斥栅栏（item 132 P1 H-1）：legacy `AgentService::run` 在已取得
/// `leases` 会话 guard 之后、装配执行之前调用。native 队列若已有同会话非终态行
/// 则返回 `AppError::Conflict`（调用方负责释放刚取得的 guard）——与 native `submit`
/// 在同一把会话 guard 锁内入队互为临界区，消除跨队列 check-then-act TOCTOU。
#[async_trait::async_trait]
pub trait SessionStartCrossGuard: Send + Sync {
    async fn check_legacy_can_start(&self, session_id: Uuid) -> AppResult<()>;
}

/// 会话互斥窄接口（框架 `adk_core::LeaseStore` 桥接；L4 可换分布式实现）。
#[async_trait::async_trait]
pub trait SessionLease: Send + Sync {
    /// 取得会话租约；已被占用（含同 owner 未过期重入）返回 None（调用方归 4002
    /// 会话冲突）。
    async fn acquire(
        &self,
        session_id: Uuid,
        owner: Uuid,
        ttl: Duration,
    ) -> AppResult<Option<SessionLeaseGuard>>;
    async fn release(&self, guard: SessionLeaseGuard) -> AppResult<()>;
    /// run 执行期 guard 续租（F-5 修复）：Ok(true)=已续（互斥域本义恢复——run
    /// 时长不受 TTL 硬上限，上限由 runLimits 承担）；Ok(false)=租约已释放/易主
    ///（stale epoch——互斥域已让渡，调用方以 durable fencing 与心跳 stale 检测
    /// 兜底）；Err=存储故障（调用方下拍重试）。
    async fn renew(&self, guard: &SessionLeaseGuard, ttl: Duration) -> AppResult<bool>;
    /// 是否被持有（框架 LeaseStore::current 为异步读，trait 同步化为 async）。
    async fn is_held(&self, session_id: Uuid) -> bool;
    /// 暴露底层框架 `LeaseStore`（若本桥直接基于它）：供 native 会话写短锁在**独立 key 命名空间**
    /// （`native-tx-write:{id}`）直接做单条原子 `acquire`/`release`，绝不占用跨链准入/legacy
    /// guard 的 `session:{id}` 锁行（M-P1-2）。默认 None 供不基于 LeaseStore 的测试 mock 回退进程内锁。
    fn raw_lease_store(&self) -> Option<Arc<dyn adk_core::LeaseStore>> {
        None
    }
}

/// 框架 `adk_core::LeaseStore` 的桥接实现（key = "session:{session_id}"）。
///
/// 可注入框架任一后端：`adk_session::SqliteLeaseStore`（solo：同文件独立 sqlx
/// 池，SQLite 单写者串行化互斥）、`adk_session::PostgresLeaseStore`（cluster：
/// 共享协调库，跨节点互斥）、`adk_core::InMemoryLeaseStore`（进程内测试形态）。
#[derive(Clone)]
pub struct StoreSessionLease {
    store: Arc<dyn adk_core::LeaseStore>,
    /// acquire 串行门闩（进程内）：防重入是"current 门 → 框架 acquire →
    /// double-check"三段组合，无锁时同 owner 并发双 acquire 存在双胜窗口
    ///（双方各自的 double-check 都可能读到自己的授予仍为最新）。门闩把三段
    /// 收成临界区——同 owner 并发重入必在 current 门被挡。临界区只有三次
    /// DB 往返（毫秒级），run 本身秒级，全局串行无感知；集群跨节点互斥不
    /// 经此锁（框架 SQL 原子仲裁，owner 口径为节点 UUID 时同节点仅一进程）。
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl StoreSessionLease {
    /// 装配约束（评审 M-1）：同一底层 store 必须恰好一个桥接实例——防重入门闩是
    /// 实例字段，两实例共享同一底层 store 时门闩互不可见，并发同 owner 双胜窗口
    /// 重现。生产装配恒单实例且各租约面共用（solo 单实例；cluster 同一实例供
    /// SessionRouter 路由面与 NodeScopedSessionLease 执行面，见 cluster_setup）。
    pub fn new(store: Arc<dyn adk_core::LeaseStore>) -> Self {
        Self {
            store,
            gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn key(session_id: Uuid) -> String {
        format!("session:{session_id}")
    }

    /// 当前有效 guard 的持有者（集群审查 M1/M2 修复——跨节点寻址事实源）：未过期
    /// guard 的 owner。集群口径 owner 恒为节点 UUID（SessionRouter.assign 的 sticky
    /// guard 与 run 侧 NodeScopedSessionLease 的 600s 执行 guard 同域）；非 UUID
    /// owner（solo 用户口径或脏数据）归 None——路由面只认节点身份。None = 全集群
    /// 无有效 guard。
    pub async fn holder(&self, session_id: Uuid) -> AppResult<Option<Uuid>> {
        Ok(self
            .store
            .current(&Self::key(session_id))
            .await
            .map_err(Self::lease_err)?
            .and_then(|l| Uuid::parse_str(&l.owner).ok()))
    }

    /// 框架 AdkError → AppError 归一：租约存储面错误统一 Internal，消息携带
    /// 框架 code 便于定位（`lease.invalid_ttl` 等入参错误与存储错误不细分——
    /// 本桥 TTL 恒为调用方常量，错误只可能是存储/连接面）。
    fn lease_err(e: adk_core::AdkError) -> AppError {
        AppError::Internal(format!("租约存储错误：{}（{}）", e.message, e.code))
    }
}

#[async_trait::async_trait]
impl SessionLease for StoreSessionLease {
    async fn acquire(
        &self,
        session_id: Uuid,
        owner: Uuid,
        ttl: Duration,
    ) -> AppResult<Option<SessionLeaseGuard>> {
        // 串行门闩：三段防重入组合的临界区（语义见字段注释）
        let _gate = self.gate.lock().await;
        let key = Self::key(session_id);
        // 防重入守卫（直替语义保持的核心）：框架 acquire 对同 owner 未过期重入会
        // 重新授予（SQL `owner = excluded.owner` 分支，框架设计为幂等重取）——本
        // 域语义同 owner 未过期重入即并发异常（同会话双 run），保守拒绝。先查
        // current：命中未过期租约一律返回 None（无论 owner 是否自己）。
        if self
            .store
            .current(&key)
            .await
            .map_err(Self::lease_err)?
            .is_some()
        {
            return Ok(None);
        }
        let Some(lease) = self
            .store
            .acquire(&key, &owner.to_string(), ttl)
            .await
            .map_err(Self::lease_err)?
        else {
            return Ok(None);
        };
        // double-check（防重入门与框架 acquire 之间的竞态窗口）：另一同 owner
        // acquire 在两步之间提交时，框架对双方都授予（epoch 递增）——current 的
        // epoch 已不是自己的授予即被并发重入覆盖，保守拒绝（双方恰好一胜一拒）。
        // epoch 单调保证同 epoch 唯一授予者，无需再比 owner。
        let current_epoch = self
            .store
            .current(&key)
            .await
            .map_err(Self::lease_err)?
            .map(|c| c.epoch as i64);
        if current_epoch != Some(lease.epoch as i64) {
            return Ok(None);
        }
        Ok(Some(SessionLeaseGuard {
            session_id,
            owner,
            generation: lease.epoch as i64,
        }))
    }

    async fn release(&self, guard: SessionLeaseGuard) -> AppResult<()> {
        // 凭据三元组（resource/owner/epoch）拼框架 Lease——框架 release 的 WHERE
        // 只用此三元组，expires_at 不参与判定（旧凭据释放恒 no-op，不误伤新持有者）。
        let lease = adk_core::lease::Lease {
            resource: Self::key(guard.session_id),
            owner: guard.owner.to_string(),
            epoch: u64::try_from(guard.generation).unwrap_or(u64::MAX),
            expires_at: chrono::Utc::now(),
        };
        self.store.release(&lease).await.map_err(Self::lease_err)
    }

    fn raw_lease_store(&self) -> Option<Arc<dyn adk_core::LeaseStore>> {
        Some(Arc::clone(&self.store))
    }

    async fn renew(&self, guard: &SessionLeaseGuard, ttl: Duration) -> AppResult<bool> {
        // 凭据三元组拼框架 Lease（与 release 同形——框架 renew 的 WHERE 用
        // resource/owner/epoch 判定）。stale epoch（已释放/易主）映射 Ok(false)
        // 而非 Err：续租失联是互斥域让渡的正常信号（调用方据此退出续租），
        // 不是存储故障。
        let lease = adk_core::lease::Lease {
            resource: Self::key(guard.session_id),
            owner: guard.owner.to_string(),
            epoch: u64::try_from(guard.generation).unwrap_or(u64::MAX),
            expires_at: chrono::Utc::now(),
        };
        match self.store.renew(&lease, ttl).await {
            Ok(_) => Ok(true),
            Err(e) if e.code == adk_core::lease::LEASE_STALE_EPOCH_CODE => Ok(false),
            Err(e) => Err(Self::lease_err(e)),
        }
    }

    async fn is_held(&self, session_id: Uuid) -> bool {
        self.store
            .current(&Self::key(session_id))
            .await
            .map(|c| c.is_some())
            // 查询失败保守按未持有（原实现同语义；run 互斥侧另有进程内二次确认）
            .unwrap_or(false)
    }
}

/// serve 装配输入（L4 server-core 组装）。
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
    pub leases: Arc<dyn SessionLease>,
    /// native 开启时注入的跨队列反向检查钩子（默认 None = legacy 行为零差异）。
    pub native_cross_guard: Option<Arc<dyn SessionStartCrossGuard>>,
    /// 审批等待超时
    pub approval_timeout: Duration,
    /// attended run 会话互斥租约 TTL（HA H1-b 可配置化：`[ha].session_lease_ttl_secs`
    /// 换算注入，缺省 600s）。语义 = **单 run 互斥域租约的基础 TTL**（F-5 修正：
    /// run 执行期按 ttl/3 心跳续租——run 时长不受本值硬上限，上限由 runLimits
    /// 承担）；节点宕机/panic 残留 guard（无续租方）靠本值过期自愈，集群「run
    /// 进行中宕机」的接管检测窗口上限也由此值决定（takeover 门① 以未过期 guard
    /// 仲裁，fencing epoch 保安全）。集群部署调快（如 120）即缩短接管检测窗口
    /// ——代价是执行节点 DB 写抖动的容忍窗等比缩小（guard 掉租约后门① 放行，
    /// 防双跑仅剩 durable 心跳单保险，慎用）。
    pub lease_ttl: Duration,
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
    /// 记忆后端（`[memory]` 域，memory 装配模块构造）：Some 时 assemble 段每 run
    /// 经 `MemoryServiceAdapter` 构造期绑定租户/属主身份（memory_identity 隔离
    /// 映射 V1）挂入 Runner；None=`enabled=false` 零泄漏缺省（Runner 不挂
    /// memory_service，工具面无记忆能力）。
    pub memory: Option<Arc<dyn adk_memory::MemoryService>>,
    /// attended run 持久镜像面（HA H2）：Some 时在线 run 经 durable begin/claim/
    /// heartbeat/finish 镜像活跃状态（节点宕机由恢复 worker checkpoint 续跑）；
    /// None = 域关闭（存储构造失败 fail-open 降级/测试形态）——行为退化为纯内存
    /// 簿记，run 照常执行。
    pub attended_runs: Option<Arc<crate::durable::AttendedDurable>>,
    /// 治理审计挂点（对账裁定项二）：Some 时每轮 RunConfig.audit 接入——框架
    /// governed path 自动记录每次工具决定（Allowed/Denied/ApprovalRequired）与
    /// 审批决定（Approved/Rejected），经审计适配器落 audit_logs 表。None = 审计
    /// 旁路（audit feature 关闭/测试形态，行为不降级）。
    pub audit: Option<adk_core::audit_log::AuditTrail>,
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
