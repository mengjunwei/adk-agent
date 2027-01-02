//! 分层配置：默认值 → TOML 文件 → ADK_ 前缀 env 覆盖（__ 分层）。
//! 二分原则：部署拓扑与凭证进文件，租户业务配置进 DB（后续计划）。
use figment::Figment;
use figment::providers::{Env, Format, Toml};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Solo,
    Cluster,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct ServerSection {
    pub listen: String,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:0".into(),
        } // 0 = 随机端口（桌面内嵌）
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct DatabaseSection {
    pub backend: String, // "sqlite" | "postgres"（mysql 已下线，见 AppConfig::validate）
    #[serde(default)]
    pub dsn: String,
}

impl Default for DatabaseSection {
    fn default() -> Self {
        Self {
            backend: "sqlite".into(),
            dsn: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct StorageSection {
    pub backend: String,
    pub endpoint: String,
    pub bucket: String,
    /// S3 静态凭据（item 156）：显式透传 object_store，避免无凭据时走 IMDS
    /// 探测（169.254.169.254 无路由的环境每次请求先 10 连超时后整体失败）。
    /// Option + serde default 向后兼容——存量配置无键照常装载；真 AWS IAM
    /// 部署留空保留 IMDS/环境凭据语义。env 覆盖：`ADK_STORAGE__ACCESS_KEY_ID`
    /// 等同款（敏感值建议走 env 不落 toml）。
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub secret_access_key: Option<String>,
    /// S3 region：缺省 us-east-1（MinIO/RustFS 等自建端点签名的兼容安全默认）。
    #[serde(default)]
    pub region: Option<String>,
}

impl Default for StorageSection {
    fn default() -> Self {
        Self {
            backend: "local".into(),
            endpoint: String::new(),
            bucket: String::new(),
            access_key_id: None,
            secret_access_key: None,
            region: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct KvSection {
    pub backend: String,
    pub addrs: Vec<String>,
}

impl Default for KvSection {
    fn default() -> Self {
        Self {
            backend: "memory".into(),
            addrs: Vec::new(),
        }
    }
}

/// `[ha]` 段：HA 化调参（接管加速，HA H1-b）。缺省保守值 = 历史行为；
/// 集群部署按需调快（短 TTL + 密检测），互斥安全性由 lease fencing epoch 兜底。
/// solo/cluster 两档均合法——会话租约域 solo 同样消费。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct HaSection {
    /// attended run 会话互斥租约 TTL（秒）：**单 run 互斥域租约的基础 TTL**——
    /// run 执行期按 ttl/3 心跳续租（F-5），run 时长不受本值硬上限（上限由
    /// runLimits 承担）；节点宕机/panic 残留 guard（无续租方）靠本值过期自愈，
    /// 集群「run 进行中宕机」的接管检测窗口上限也由此值决定。缺省 600（历史
    /// 行为）；集群可调快（如 120）加速宕机接管——代价是执行节点 DB 写抖动的
    /// 容忍窗等比缩小（guard 掉租约后 takeover 门① 放行，防双跑仅剩 durable
    /// 心跳单保险），慎用。
    pub session_lease_ttl_secs: u64,
    /// nodes 表自注册心跳间隔（秒，P5 起无 gossip——本值即节点自注册心跳与失联
    /// 清理节奏，接管的 alive 判定输入之一）。缺省 5（历史行为）。
    pub node_sync_interval_secs: u64,
    /// attended durable run 租约 TTL（秒，HA H2）：执行心跳续租周期基数
    /// （心跳间隔 = ttl/3）与 crash 探测窗口——执行节点宕机后，恢复 worker 可
    /// 认领该 run 的延迟上限 ≈ 本值 + 恢复轮询间隔。缺省 60（与 guard TTL
    /// 600 解耦：本值只管 crash 探测，不管 run 互斥——guard 面执行期续租）。
    pub attended_lease_ttl_secs: u64,
    /// attended 恢复 worker 空闲轮询间隔（毫秒，HA H2）：claim `attended`
    /// 队列积压（crash 残留/未认领 run）的周期；inline 交接（同节点 begin 排干
    /// 捎带）不经此间隔。缺省 2000。
    pub attended_poll_interval_ms: u64,
    /// **P5 起已移除的配置项（迁移注记）**：`native_kernel_enabled` 与
    /// `native_kernel_rollout_percent` 已随 P5 legacy 残留清零整体删除——native 是
    /// 唯一执行路径，无开关无灰度（准入只看 drain-pin 与会话存在性；紧急回退 =
    /// 回滚部署 P5- 更早版本二进制，见蓝图 §5 P4「开关口径声明」P5 补记）。存量
    /// toml 中的这两个键被 serde 忽略，可留可删。
    /// 原生 DurableWorker 单 attempt `run_timeout`（秒，默认 600）：超时由框架判 Failed
    /// 并经 `on_finish` 兜底发 RunError 终态行/帧；也约束优雅停机最坏等待。
    pub native_kernel_run_timeout_secs: u64,
    /// 原生 LlmAgent 装配缓存最大条目数（默认 256，超出按最近最少使用 LRU 淘汰）。
    pub native_agent_cache_max_entries: u32,
    /// 跨节点 steer `dispatched` 未确认回收阈值（秒，默认 30；仅在原 attempt 非 Running 时回收）。
    pub native_steer_reclaim_secs: u64,
    /// 原生内核后台对账（approve wake 对账、EXHAUST 终态 sweep 与周期 GC）轮询周期（秒，默认 5；
    /// 避免 500ms 高频空转全量拉表）。
    pub native_kernel_reconcile_interval_secs: u64,
    /// 原生终态 run 行（`adk_runs` 中 `queue = 'attended-native'` 且 state 为
    /// completed/failed/cancelled）的保留期（秒，默认 7 天）。GC 只按本队列 +
    /// 终态 + `updated_at_us` 过保留期显式分批删（`LIMIT 500` 循环到删完或达单轮
    /// 上限），**绝不清 legacy `attended` 与 goal/subagent `tasks` 队列**——框架
    /// `prune` 的 SQL 无 queue 过滤会误删，故绝不调用它。下限 3600（1 小时）：
    /// 过短会误删仍在排障/回放窗口内的终态行。
    pub native_kernel_finished_retain_secs: u64,
    /// P2-B2 工作区租约 TTL（秒，D-B2-2 owner 裁定缺省 300=cortex 生产缺省）：
    /// `workspace-project:{pid}` 全集群同项目互斥域的基础 TTL（共享 `adk_leases`，
    /// 零新表）；guard 未及 release 的崩溃窗内按本值过期自愈。QA 接管轮可调快。
    pub workspace_lease_ttl_secs: u64,
    /// P2-B2 工作区租约心跳续租周期（秒，D-B2-2 缺省 60）：独立 task renew，
    /// 撞 stale epoch 即 LeaseLost 收口（分区间假死检测窗口 ≈ 本值）。
    pub workspace_lease_heartbeat_secs: u64,
}

impl Default for HaSection {
    fn default() -> Self {
        Self {
            session_lease_ttl_secs: 600,
            node_sync_interval_secs: 5,
            attended_lease_ttl_secs: 60,
            attended_poll_interval_ms: 2000,
            native_kernel_run_timeout_secs: 600,
            native_agent_cache_max_entries: 256,
            native_steer_reclaim_secs: 30,
            native_kernel_reconcile_interval_secs: 5,
            native_kernel_finished_retain_secs: 7 * 24 * 3600,
            workspace_lease_ttl_secs: 300,
            workspace_lease_heartbeat_secs: 60,
        }
    }
}

impl HaSection {
    /// 装配校验：下限保护——TTL 低于下限则互斥/路由窗口失真（租约在单次
    /// DB 往返+run 调度开销内就过期，接管风暴）。无上限（运维自治）。
    ///
    /// # Errors
    /// 任一字段低于下限时 `AppError::Invalid`。
    pub fn validate(&self) -> AppResult<()> {
        if self.session_lease_ttl_secs < 10 {
            return Err(AppError::Invalid(format!(
                "[ha] session_lease_ttl_secs 必须 ≥ 10（单 run 互斥域租约基础 TTL 的下限），实际 {}",
                self.session_lease_ttl_secs
            )));
        }
        if self.node_sync_interval_secs < 1 {
            return Err(AppError::Invalid(format!(
                "[ha] node_sync_interval_secs 必须 ≥ 1，实际 {}",
                self.node_sync_interval_secs
            )));
        }
        if self.attended_lease_ttl_secs < 10 {
            return Err(AppError::Invalid(format!(
                "[ha] attended_lease_ttl_secs 必须 ≥ 10（crash 探测窗口下限），实际 {}",
                self.attended_lease_ttl_secs
            )));
        }
        if self.attended_poll_interval_ms < 200 {
            return Err(AppError::Invalid(format!(
                "[ha] attended_poll_interval_ms 必须 ≥ 200（恢复轮询间隔下限），实际 {}",
                self.attended_poll_interval_ms
            )));
        }
        if self.native_kernel_run_timeout_secs < 1 {
            return Err(AppError::Invalid(
                "[ha] native_kernel_run_timeout_secs 必须 ≥ 1".to_string(),
            ));
        }
        if self.native_kernel_reconcile_interval_secs < 1 {
            return Err(AppError::Invalid(
                "[ha] native_kernel_reconcile_interval_secs 必须 ≥ 1".to_string(),
            ));
        }
        if self.native_kernel_finished_retain_secs < 3600 {
            return Err(AppError::Invalid(format!(
                "[ha] native_kernel_finished_retain_secs 必须 ≥ 3600（终态 run 行保留期下限 1 小时），实际 {}",
                self.native_kernel_finished_retain_secs
            )));
        }
        if self.workspace_lease_ttl_secs < 10 {
            return Err(AppError::Invalid(format!(
                "[ha] workspace_lease_ttl_secs 必须 ≥ 10（工作区租约互斥域 TTL 下限），实际 {}",
                self.workspace_lease_ttl_secs
            )));
        }
        if self.workspace_lease_heartbeat_secs < 1 {
            return Err(AppError::Invalid(format!(
                "[ha] workspace_lease_heartbeat_secs 必须 ≥ 1（工作区租约心跳下限），实际 {}",
                self.workspace_lease_heartbeat_secs
            )));
        }
        if self.workspace_lease_heartbeat_secs * 2 >= self.workspace_lease_ttl_secs {
            return Err(AppError::Invalid(format!(
                "[ha] workspace_lease_heartbeat_secs（{}）必须显著小于 workspace_lease_ttl_secs（{}）——心跳周期逼近 TTL 时分区间假死窗口失真",
                self.workspace_lease_heartbeat_secs, self.workspace_lease_ttl_secs
            )));
        }
        Ok(())
    }
}

/// goal 无人值守审批档（差异仅在平台记录；框架共用同一停靠原语）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GoalApprovalMode {
    /// 暂停档（默认）：无人值守轮遇审批即置 paused 等人工，用户在场恢复重试。
    #[default]
    Pause,
    /// 等待档：goal 保持 active，停靠 `wait_expires_secs` 时限，超时自然恢复重跑。
    Wait,
}

/// goal 单轮硬顶默认档（随 run input 的 runLimits 走；worker 侧只窄不宽）。
/// 三字段全 None = 不设单轮硬顶（仅受 goal 累计 token_budget 约束）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(default, rename_all = "lowercase")]
pub struct GoalRunBudget {
    /// 单轮最大模型调用次数。
    pub max_model_calls: Option<u64>,
    /// 单轮最大 token 总量（输入+输出合计）。
    pub max_total_tokens: Option<u64>,
    /// 单轮最大墙钟时长（秒）。
    pub max_wall_time_secs: Option<u64>,
}

/// `[goal]` 段：无人值守 goal 编排装配参数（唯一来源；worker 侧经
/// `GoalWorkerConfig::from_section` 消费换算）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct GoalSection {
    /// 总开关：false 时全链零装配（无 worker、health capabilities 不带 goal 能力位）。
    pub enabled: bool,
    /// DurableRunStore 队列名（worker claim 目标）。
    pub queue: String,
    /// worker 并发数（单进程；集群每节点同构 spawn）。
    pub workers: u32,
    /// 租约时长（秒）：认领后心跳续租窗口，过期即视为执行者失联、他人可接管。
    pub lease_ttl_secs: u64,
    /// 空队列轮询间隔（毫秒）。
    pub poll_interval_ms: u64,
    /// 心跳间隔（秒）：必须显著小于 `lease_ttl_secs`（建议 ttl/3）——否则租约会在
    /// 两次心跳之间过期、被误判失联（from_section 做硬校验）。
    pub heartbeat_interval_secs: u64,
    /// 最大尝试次数（租约恢复计入；达上限判死防循环）。
    pub max_attempts: u32,
    /// 审批无人值守档（默认 Pause）。
    pub approval_mode: GoalApprovalMode,
    /// Wait 档停靠时限（秒）：超时 not_before 到期自然恢复重跑。
    pub wait_expires_secs: u64,
    /// 单轮硬顶默认档。
    pub run_budget: GoalRunBudget,
    /// 连续零进展轮数阈值：达阈值置 blocked 并停止续跑。
    pub empty_run_blocked_threshold: u32,
    /// goal 校验轮间隔（F1 goal 校验轮）：每 N 轮续跑插入一次独立校验轮（校验
    /// prompt 要求模型输出 `GOAL_VERDICT: complete|incomplete` 结构化判定，
    /// complete 置 complete 停链 / incomplete 续跑）——防"非空输出原地打转"的
    /// 空转漏网（连击保护只计零进展轮，非空文本轮判不出完成）。0 = 禁用校验轮
    /// （既有行为）。另有预算水位触发：token_budget 剩余 ≤25% 时无论轮次先校验
    /// （见 lifecycle::should_verify——两条件任一命中即插校验轮）。
    pub verify_every_rounds: u32,
}

impl Default for GoalSection {
    fn default() -> Self {
        Self {
            enabled: false,        // 未显式开启即禁用（写段不等于开启）
            queue: "tasks".into(), // 中性队列名：goal/scheduler 共享同一 worker（2026-12-06 对齐裁定）
            workers: 1,
            lease_ttl_secs: 30,
            poll_interval_ms: 500,
            heartbeat_interval_secs: 10, // = lease_ttl/3
            max_attempts: 3,
            approval_mode: GoalApprovalMode::Pause,
            wait_expires_secs: 3600,
            run_budget: GoalRunBudget::default(),
            empty_run_blocked_threshold: 3,
            verify_every_rounds: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct TelemetrySection {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
}

impl TelemetrySection {
    fn default_level() -> String {
        "info".into()
    }
}

impl Default for TelemetrySection {
    fn default() -> Self {
        Self {
            otlp_endpoint: None,
            log_level: Self::default_level(),
        }
    }
}

/// scheduler 域配置（二期 P2 触发层）：驱动循环装配参数。
/// 消费侧（worker 消费 enqueue 的 run）归 goal 域 worker（主控 Task 6 产物，
/// 队列名中性 "tasks" 双方对齐）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct SchedulerSection {
    /// 总开关：false 时全链零装配（无驱动循环、health capabilities 不带 scheduler 位）
    pub enabled: bool,
    /// durable run enqueue 队列名（中性 "tasks"——goal/scheduler 共享同一 worker）
    pub queue: String,
    /// 驱动循环空闲轮询间隔（毫秒）
    pub poll_interval_ms: u64,
    /// MissedFirePolicy::CatchUp 的补跑上限
    pub catch_up_limit: u32,
    /// schedule store 独立 SQLite 文件 DSN（solo 专用；与业务库物理隔离，双池裁决
    /// 沿用）。cluster 态不读本字段——schedule store 落共享库（[database] dsn，PG；
    /// 加载期校验 cluster+scheduler 强制 postgres，见 validate）
    pub dsn: String,
}

impl Default for SchedulerSection {
    fn default() -> Self {
        Self {
            enabled: false,
            queue: "tasks".into(),
            poll_interval_ms: 1_000,
            catch_up_limit: 3,
            dsn: "sqlite://data/adk-schedules.db?mode=rwc".into(),
        }
    }
}

/// `[subagent] blocking_timeout_secs` 默认值（item 338 D-3 常量单源）：blocking
/// 等待的自有上限（秒）；须小于父 attended run 的单 attempt 超时
///（[ha] native_kernel_run_timeout_secs，默认 600）——装配处取二者小值收敛。
pub const DEFAULT_BLOCKING_TIMEOUT_SECS: u64 = 600;

/// `[subagent]` 段：子代理域装配参数（二期 subagent P3；host/sweeper 侧消费换算）。
/// **无 default_budget 字段**——预算 carve 缺省 = 框架对半分
///（`BudgetTracker::carve`），不另设默认。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct SubagentSection {
    /// 总开关：false 时全链零装配（host 不建/四工具不注册/capabilities 不带/
    /// sweeper 不 spawn）。
    pub enabled: bool,
    /// 子 run enqueue 队列名（中性 "tasks"——goal/scheduler/subagent 共享同一 worker）。
    pub queue: String,
    /// 树深度上限（V1 默认 1——禁嵌套子代理；超限 host 拒绝 subagent.refused）。
    pub max_depth: u32,
    /// 每父会话并发活跃子代理上限（超限 host 拒绝）。
    pub max_running: u32,
    /// notice 文本长度上限（字符）。
    pub notice_max_chars: usize,
    /// 孤儿登记清理窗口（秒）：无 runs 且超窗的 launch 残条删除（幂等键释放）。
    pub orphan_ttl_secs: u64,
    /// 孤儿清理 sweep 周期（秒）。
    pub sweep_interval_secs: u64,
    /// fork 复制 codec 行条数上限：mode=fork 时父会话历史复制到子会话的行数上界
    /// （筛选+尾部修剪后计）——超限 host 拒绝 `subagent.refused`（语义完整性优先，
    /// 不截断复制）。
    pub fork_max_events: usize,
    /// fork 复制 text 累计字节上限：复制行 text 全文逐行累计的上界——超限 host
    /// 拒绝 `subagent.refused`。
    pub fork_max_text_bytes: usize,
    /// blocking 派发等待上限（秒；item 338 D-1/D-3）：attended 父轮 start_subagent
    /// 恒 blocking——工具 await 子 run 终态（终答随回执进父上下文，Zed 同款）；
    /// 等待超限降级为非 blocking（返回「转后台继续跑」说明，子任务不取消）。
    /// 0 = 不设自有上限（仍受父 run_timeout 约束）。实际等待上限 = min(本值,
    /// 父 run 剩余预算 − 安全余量)，由装配处收敛——本值 ≥ 父 run_timeout 时
    /// 装配告警（等待会顶死父 run 超时预算）。
    pub blocking_timeout_secs: u64,
}

impl Default for SubagentSection {
    fn default() -> Self {
        Self {
            enabled: false,        // 未显式开启即禁用（kill switch 默认关）
            queue: "tasks".into(), // 中性队列名：goal/scheduler/subagent 共享同一 worker
            max_depth: 1,          // V1 禁嵌套（多级树留后续批次）
            max_running: 8,
            notice_max_chars: 4000,
            orphan_ttl_secs: 600,
            sweep_interval_secs: 60,
            fork_max_events: 2000, // fork 复制行数上限（防超大父会话复制失控）
            fork_max_text_bytes: 4_194_304, // fork 复制 text 累计字节上限（4 MiB）
            blocking_timeout_secs: DEFAULT_BLOCKING_TIMEOUT_SECS, // item 338 D-3：600s 常量单源
        }
    }
}

impl SubagentSection {
    /// 装配校验：`max_depth` 仅允许 1。V1 host 的 depth 判定是 subagent- 前缀
    /// 二值形态（顶层父 depth=1 / 嵌套请求 depth=2），不随代际累加——`max_depth`
    /// 配 >1 无表达面（配置死路），启动即拒。多级树扩展留后续批次，届时 depth
    /// 判定与本上限同步放开。
    ///
    /// # Errors
    /// `max_depth > 1` 时 `AppError::Invalid`。
    pub fn validate(&self) -> AppResult<()> {
        if self.max_depth > 1 {
            return Err(AppError::Invalid(format!(
                "[subagent] max_depth 仅支持 1（V1 单层嵌套，禁多级树），实际 {}",
                self.max_depth
            )));
        }
        Ok(())
    }
}

/// `[skill]` 段：skill 域装配参数（二期 skill P2；admin 服务/装配侧消费）。
/// kill switch 总开关语义：false 时全链零装配（管理服务不建/工具集不进
/// CombinedToolset/capabilities 不带）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct SkillSection {
    /// 总开关：false 时全链零装配（三断面全零）。
    pub enabled: bool,
    /// 本地物化目录（DB 单源 → 文件供给缓存；None → 装配期按 `{data}/skills`
    /// 解析——skill `.md` 全文落盘供框架文件系索引/资源读取）。
    pub materialize_dir: Option<String>,
    /// 单 skill 内容字节上限（安装期校验，防超大文本治理失控）。
    pub max_content_bytes: usize,
    /// 每租户 skill 数上限（安装期校验）。
    pub max_per_tenant: usize,
    /// 同时激活 skill 数上限（透传框架 SkillToolsetConfig）。
    pub max_active_skills: usize,
    /// load_skill 指令字符上限（透传 SkillToolsetConfig.max_instruction_chars）。
    /// 默认 40_000（框架默认 8_000 会把合法大技能指令腰斩）；允许区间
    /// [1_000, 262_144]——上限 256K 字符防单技能指令挤爆上下文窗口。
    pub max_instruction_chars: usize,
    /// load_skill_resource 资源字符上限（透传 SkillToolsetConfig.max_resource_chars）。
    /// 默认 16_000（与框架默认一致）；允许区间 [1_000, 262_144]。
    pub max_resource_chars: usize,
    /// 上传压缩包原始大小上限（默认 50 MiB；multipart body limit 同步按此 + 头部余量放宽）。
    pub max_archive_bytes: usize,
    /// 解压后累计字节上限（默认 200 MiB，防 zip bomb）。
    pub max_unpacked_bytes: usize,
    /// 压缩包内文件条目数上限（默认 4096）。
    pub max_archive_files: usize,
}

impl Default for SkillSection {
    fn default() -> Self {
        Self {
            enabled: false, // 未显式开启即禁用（kill switch 默认关）
            materialize_dir: None,
            max_content_bytes: 262_144, // 256 KiB
            max_per_tenant: 200,
            max_active_skills: 8,
            max_instruction_chars: 40_000,
            max_resource_chars: 16_000,
            max_archive_bytes: 50 * 1024 * 1024,
            max_unpacked_bytes: 200 * 1024 * 1024,
            max_archive_files: 4096,
        }
    }
}

impl SkillSection {
    /// 装配校验：上限档防配置死路（`max_content_bytes < 1024` 时任何合法 skill
    /// 都装不进；`> 4 MiB` 超大文本治理失控；`max_per_tenant < 1` 装不进任何 skill）。
    ///
    /// # Errors
    /// 上限越界时 `AppError::Invalid`。
    pub fn validate(&self) -> AppResult<()> {
        const FOUR_MIB: usize = 4 * 1024 * 1024;
        if self.max_content_bytes < 1024 {
            return Err(AppError::Invalid(format!(
                "[skill] max_content_bytes 必须 ≥ 1024 字节，实际 {}",
                self.max_content_bytes
            )));
        }
        if self.max_content_bytes > FOUR_MIB {
            return Err(AppError::Invalid(format!(
                "[skill] max_content_bytes 必须 ≤ 4 MiB（4194304 字节），实际 {}",
                self.max_content_bytes
            )));
        }
        if self.max_per_tenant < 1 {
            return Err(AppError::Invalid(format!(
                "[skill] max_per_tenant 必须 ≥ 1，实际 {}",
                self.max_per_tenant
            )));
        }
        const MIN_CHARS: usize = 1_000;
        const MAX_CHARS: usize = 262_144;
        if !(MIN_CHARS..=MAX_CHARS).contains(&self.max_instruction_chars) {
            return Err(AppError::Invalid(format!(
                "[skill] max_instruction_chars 必须在 {MIN_CHARS}..={MAX_CHARS} 字符内，实际 {}",
                self.max_instruction_chars
            )));
        }
        if !(MIN_CHARS..=MAX_CHARS).contains(&self.max_resource_chars) {
            return Err(AppError::Invalid(format!(
                "[skill] max_resource_chars 必须在 {MIN_CHARS}..={MAX_CHARS} 字符内，实际 {}",
                self.max_resource_chars
            )));
        }
        const ONE_MIB: usize = 1024 * 1024;
        if !(ONE_MIB..=512 * ONE_MIB).contains(&self.max_archive_bytes) {
            return Err(AppError::Invalid(format!(
                "[skill] max_archive_bytes 必须在 1..=512 MiB 内，实际 {}",
                self.max_archive_bytes
            )));
        }
        if !(ONE_MIB..=4 * 1024 * ONE_MIB).contains(&self.max_unpacked_bytes) {
            return Err(AppError::Invalid(format!(
                "[skill] max_unpacked_bytes 必须在 1..=4096 MiB 内，实际 {}",
                self.max_unpacked_bytes
            )));
        }
        if !(1..=100_000).contains(&self.max_archive_files) {
            return Err(AppError::Invalid(format!(
                "[skill] max_archive_files 必须在 1..=100000 内，实际 {}",
                self.max_archive_files
            )));
        }
        Ok(())
    }
}

/// 记忆域后端档（`[memory] backend`；lowercase 线格式）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum MemoryBackend {
    /// 单机 SQLite（FTS5 关键词；solo 缺省档）。
    #[default]
    Sqlite,
    /// 集群共享 PostgreSQL（V1 纯关键词——后端自带 tsvector 回落；cluster 态必须档）。
    Postgres,
}

/// `[memory.sqlite]` 子段：单机后端落盘位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct MemorySqliteSection {
    /// SQLite 文件路径（装配侧转 `sqlite://{path}?mode=rwc` DSN；独立文件与业务库
    /// 物理隔离，双池裁决沿用）。
    pub path: String,
}

impl Default for MemorySqliteSection {
    fn default() -> Self {
        Self {
            path: "data/adk-memory.db".into(),
        }
    }
}

/// `[memory.postgres]` 子段：集群后端连接参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct MemoryPostgresSection {
    /// PG 连接串（enabled=true 且 backend=postgres 必填非空，装配校验收口）。
    pub dsn: String,
}

/// `[memory]` 段：长期记忆域（adk-memory 双后端，配置驱动择一装配）。
/// kill switch 总开关语义：false 时不构造后端、Runner 不挂 memory（零泄漏缺省）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct MemorySection {
    /// 总开关：false 时全链零装配（无后端构造、capabilities 不带记忆位）。
    pub enabled: bool,
    /// 后端档：sqlite（单机缺省）/ postgres（集群）。
    pub backend: MemoryBackend,
    /// SQLite 后端子段。
    pub sqlite: MemorySqliteSection,
    /// PostgreSQL 后端子段。
    pub postgres: MemoryPostgresSection,
}

impl Default for MemorySection {
    fn default() -> Self {
        Self {
            enabled: false, // 未显式开启即禁用（kill switch 默认关，写段不等于开启）
            backend: MemoryBackend::Sqlite,
            sqlite: MemorySqliteSection::default(),
            postgres: MemoryPostgresSection::default(),
        }
    }
}

/// `[vision]` 段（item 186 期C1）：视觉治理域——ImagePrivacyGuardrail 出站审计
/// （每个出站模型请求的图像 part 过 EgressGate：默认 allow 规则、只记审计不拦截
/// ——与镜像默认一致）+ capabilities `vision` 能力位上报。feature `vision` 控
/// 编译面（server-core），本开关控装配面（双层自洽——skill 同款）；零本地推理
///（owner 2026-12-28）：本域不做任何本地推理，出站规则只管「哪些图可离开机器」。
/// Default = enabled:false（零装配缺省；`bool::default` 即 false——derive 直出）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct VisionSection {
    /// 总开关：false 时全链零装配（guardrail 不挂、capabilities 不上报）。
    pub enabled: bool,
}

/// `[workspace]` 工作区层配置（item229 P1 worktree 基座）。**恒启用无开关**（设计
/// §8.1/ADR-01 owner 定案：开关=双执行面长期共存前科；git CLI 升为必备部署依赖，
/// serve 启动自检 fail-closed）——本段只有调参键，无 enabled 键。缺省值沿 cortex
/// 生产缺省（设计 D4），全量 clamp 防御（0/超限回落默认）；reports 配额 v1 默认关
/// （D9：产物面=对象存储抄送已有治理）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct WorkspaceSection {
    /// worktree 空闲淘汰阈值（小时）：`now - last_finish` 超阈 → 补收尾 + remove_worktree。
    pub worktree_idle_evict_hours: u64,
    /// 大文件防线阈值（MB）：finish staged 单文件超阈出列不进分支（经变更集回写送达）。
    pub worktree_large_file_mb: u64,
    /// 已删会话分支后悔窗（天）：收历史对已删会话分支过窗删除。
    pub worktree_branch_retain_days: u64,
    /// 后台维护任务周期（小时）：淘汰/无主回收/收历史/index.lock 清理同一遍固定串行。
    pub worktree_harvest_interval_hours: u64,
    /// 共享区 `reports/` 总量上限（MB；0 = 配额关——D9 v1 默认关）。
    pub reports_max_mb: u64,
    /// 共享区 `reports/` 保留期（天；0 = 不按期清理）。
    pub reports_retention_days: u64,
    /// worktree git 对象库（主仓 `.git` 目录）配额（MB；0 = 关——默认关，与
    /// reports 配额同款「配额默认关」惯例）。
    /// 口径（item229 P3③，轻量实现）：超配额 → **收历史早触发**（该 project 的
    /// squash+分支收压+gc 在维护锁内提前执行——gc 已是收敛机制的尽头）+ 收历史
    /// 后仍超 → `warn` 升级告警（运维信号：超额多为活跃会话分支近期轨迹体积，
    /// 随空闲淘汰/收压自然回落；**不做拒绝写入**——git 写面是 finish 系统侧与
    /// 经审批的模型操作，配额拒绝会把用户成果拒在共享区外，告警+触发是正确语义）。
    /// 配额开时维护 tick 加密到 min(收历史周期, 1h) 巡检密度。
    pub worktree_git_quota_mb: u64,
}

impl Default for WorkspaceSection {
    fn default() -> Self {
        Self {
            worktree_idle_evict_hours: 24,
            worktree_large_file_mb: 50,
            worktree_branch_retain_days: 7,
            worktree_harvest_interval_hours: 24,
            reports_max_mb: 0,
            reports_retention_days: 0,
            worktree_git_quota_mb: 0,
        }
    }
}

impl WorkspaceSection {
    /// clamp 防御读取（0/超限回落默认——配置脏值不放大为行为异常）。
    /// 上限取「30 天」系合理运维上界：淘汰/收历史周期不可能比一个月还疏。
    fn clamped(value: u64, default: u64) -> u64 {
        if value == 0 || value > 24 * 30 {
            default
        } else {
            value
        }
    }

    pub fn worktree_idle_evict_secs(&self) -> u64 {
        Self::clamped(self.worktree_idle_evict_hours, 24) * 3600
    }

    pub fn worktree_large_file_bytes(&self) -> u64 {
        let mb = Self::clamped(self.worktree_large_file_mb, 50);
        mb.saturating_mul(1024 * 1024)
    }

    pub fn worktree_branch_retain_secs(&self) -> u64 {
        Self::clamped(self.worktree_branch_retain_days, 7) * 86400
    }

    pub fn worktree_harvest_interval_secs(&self) -> u64 {
        Self::clamped(self.worktree_harvest_interval_hours, 24) * 3600
    }

    /// reports/ 配额（字节；0=关）。上限语义：纯上限非周期值，0 是合法的「关」——
    /// 不走 clamped（0 语义不同），只防 u64 溢出换算。
    pub fn reports_max_bytes(&self) -> u64 {
        self.reports_max_mb.saturating_mul(1024 * 1024)
    }

    /// git 对象库配额（字节；0=关）——同 reports_max_bytes 换算口径（纯上限，
    /// 0 是合法「关」，不走 clamped）。
    pub fn worktree_git_quota_bytes(&self) -> u64 {
        self.worktree_git_quota_mb.saturating_mul(1024 * 1024)
    }

    pub fn reports_retention_secs(&self) -> u64 {
        self.reports_retention_days.saturating_mul(86400)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct AppConfig {
    pub profile: Profile,
    pub server: ServerSection,
    pub database: Option<DatabaseSection>,
    pub storage: Option<StorageSection>,
    pub kv: Option<KvSection>,
    /// HA 化调参段（接管加速）：缺省保守值 = 历史行为，solo/cluster 均合法
    pub ha: HaSection,
    pub goal: Option<GoalSection>,
    pub telemetry: TelemetrySection,
    /// scheduler 域（二期 P2 触发层）：默认关闭——enabled=true 时装配驱动循环
    pub scheduler: SchedulerSection,
    /// board 域（二期 board P4）：默认关闭——enabled=true 时装配板工具/消费注入
    pub board: BoardSection,
    /// subagent 域（二期 subagent P3）：默认关闭——enabled=true 时装配
    /// host/四工具/sweeper（kill switch 三断面全零）
    pub subagent: SubagentSection,
    /// skill 域（二期 skill P2）：默认关闭——enabled=true 时装配管理服务/
    /// 工具集/能力位（kill switch 三断面全零）
    pub skill: SkillSection,
    /// 记忆域（adk-memory 双后端）：默认关闭——enabled=true 时按 backend 装配
    /// 记忆后端并挂入 Runner（零泄漏缺省）
    pub memory: MemorySection,
    /// web_fetch 域：默认关闭——enabled=true 时装配 web_fetch 内置工具
    ///（服务端进程直抓公网 URL，经 SSRF egress 守卫；审批走三层裁决）
    pub web_fetch: WebFetchSection,
    /// browser 域：默认关闭——enabled=true 时挂载 adk-browser 真浏览器工具集
    ///（全档：交互/Cookie/PDF；需宿主机 WebDriver 端点可达）
    pub browser: BrowserSection,
    /// vision 域（item 186 期C1）：默认关闭——enabled=true（且编译面 feature
    /// `vision` 开）时装配 ImagePrivacyGuardrail 出站审计与 `vision` 能力位
    pub vision: VisionSection,
    /// 工作区层（item229 P1 worktree 基座）：恒启用无开关——本段只有调参键，
    /// 缺省沿 cortex 生产缺省（D4），clamp 防御 0/超限回落默认
    pub workspace: WorkspaceSection,
    /// hooks 域：默认关闭——enabled=true 时工具调用前后执行管理员配置的命令
    ///（[[hooks.rules]] 审计/护栏脚本）
    pub hooks: HooksSection,
    /// 工具失败→反思注入域：默认关闭——enabled=true 时生产装配点注册
    /// retry-reflect 插件（失败工具调用改写为反思提示，模型自纠重试）
    pub retry_reflect: RetryReflectSection,
}

/// board 域配置（二期 board P4）：开关语义只控制板工具与消费注入
///（pending 通道与板域整体缺席的粒度权衡，登记 deviations——参照实现为
/// "pending 恒用"三粒度）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct BoardSection {
    /// 板工具 + 消费注入总开关（默认关闭，参照实现 BoardConfig.enabled 默认 false 同款）
    pub enabled: bool,
    /// 实时通知自动消费档（B4-b §9.3）：Auto=空闲+在线自动 enqueue 消费 run；
    /// NotifyOnly=只推 BoardMessageArrived 提示，消费由用户发起下一 run 时 drain
    pub auto_consume: AutoConsumeMode,
}

/// 实时通知自动消费档（B4-b §9.3；snake_case 线格式）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AutoConsumeMode {
    /// 空闲 + 在线：自动 enqueue board-consume 消费 run（默认档）
    #[default]
    Auto,
    /// 仅提示：只推 BoardMessageArrived SSE，消费由用户发起下一 run 时 drain
    NotifyOnly,
}

/// `[web_fetch]` 段：联网抓取域。enabled=true 时注册 web_fetch 内置工具
///（服务端进程直抓公网 URL → markdown → 小模型按 prompt 回答；SSRF egress
/// 守卫 fail-closed；审批默认 Ask、standing rule 按域名记住、文档域预白名单
/// 免审批）。user_agent 缺省为内置描述性自报 UA（adk-agent/<版本> (+repo)）；
/// UA 嗅探 WAF 部署可覆盖为浏览器形态（真机回归：部分站点对自报 UA 降级出
/// JS 空壳页）。管线其余档位（截断/超时/缓存 TTL）随 ZCode 对齐规格固定。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct WebFetchSection {
    /// 总开关：false 时工具不注册（capability 面缺席）
    pub enabled: bool,
    /// 出口 UA 覆盖：空/缺省 = 内置描述性自报 UA（adk-agent/<版本> (+repo url)）；
    /// UA 嗅探 WAF 部署可设浏览器形态 UA（BROWSER_USER_AGENT 同款）
    pub user_agent: String,
}

/// `[browser]` 段：真浏览器域（adk-browser，WebDriver/thirtyfour 驱动）。
/// enabled=true 时注册全档浏览器工具集（导航/提取/等待/截图/PDF/交互/Cookie/
/// 窗口/frames）——web_fetch 空内容护栏的升级通道（JS 壳/SPA/UA 反爬页），
/// 含登录态（Cookie 注入）与表单交互。治理：`browser_navigate` 走 URL 审批
/// （预白名单免卡、standing 按域名记住）、动作类 20 工具（交互/Cookie 变更/
/// 窗口变更）走动作审批、读取/提取/截图/PDF 直通；`browser_evaluate_js`/
/// `browser_file_upload` 危险面永不挂载。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct BrowserSection {
    /// 总开关：false 时工具集不挂载（capability 面缺席）
    pub enabled: bool,
    /// 浏览器引擎（chrome|edge|firefox；需对应 WebDriver 端点可达）
    pub browser_type: String,
    /// 无头模式（服务器场景默认 true；headed 更接近真人指纹，反爬需要时关）
    pub headless: bool,
    /// WebDriver 端点（chromedriver/msedgedriver/selenium；BrowserConfig 同款默认值）
    pub webdriver_url: String,
    /// 自定义 UA（缺省用浏览器原生 UA——真浏览器指纹，天然过 UA 嗅探）
    pub user_agent: Option<String>,
}

impl BrowserSection {
    /// 引擎名收口：仅 chrome|edge|firefox（配置死路前置，装配面零歧义）。
    pub fn validate(&self) -> AppResult<()> {
        match self.browser_type.as_str() {
            "chrome" | "edge" | "firefox" => Ok(()),
            other => Err(AppError::Invalid(format!(
                "[browser].browser_type 仅支持 chrome/edge/firefox，收到：{other}"
            ))),
        }
    }
}

impl Default for BrowserSection {
    fn default() -> Self {
        Self {
            enabled: false,
            browser_type: "chrome".into(),
            headless: true,
            webdriver_url: "http://localhost:4444".into(),
            user_agent: None,
        }
    }
}

/// `[[hooks.rules]]` 段：工具生命周期钩子（借鉴 harness §7.22）——管理员配置的
/// shell 命令在工具调用前后执行（审计/护栏脚本）。`event` 取 pre_tool|post_tool；
/// `match` 为工具名 glob（缺省匹配全部；`*` 通配、`prefix*` 前缀）；pre_tool 且
/// `fail_closed=true` 时命令失败即阻断工具执行（护栏语义），post_tool 恒观察不阻断。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct HooksSection {
    /// 总开关：false 时钩子全部不生效
    pub enabled: bool,
    /// 钩子规则表
    pub rules: Vec<HookSpecConfig>,
}

/// 单条钩子规则。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct HookSpecConfig {
    /// pre_tool | post_tool
    pub event: String,
    /// 要执行的 shell 命令（cmd /C 或 sh -c）
    pub command: String,
    /// 工具名 glob（缺省全部）；`match` 是 serde 键名（Rust 字段名避关键字）
    #[serde(rename = "match")]
    pub match_glob: Option<String>,
    /// 命令超时（秒）
    pub timeout_sec: u64,
    /// pre_tool 命令失败时是否阻断工具执行
    pub fail_closed: bool,
}

impl Default for HookSpecConfig {
    fn default() -> Self {
        Self {
            event: "pre_tool".into(),
            command: String::new(),
            match_glob: None,
            timeout_sec: 10,
            fail_closed: false,
        }
    }
}

impl HooksSection {
    /// 词表/必填收口：event ∈ {pre_tool, post_tool}、command 非空、超时 ≥1s。
    pub fn validate(&self) -> AppResult<()> {
        for (i, r) in self.rules.iter().enumerate() {
            match r.event.as_str() {
                "pre_tool" | "post_tool" => {}
                other => {
                    return Err(AppError::Invalid(format!(
                        "[hooks.rules[{i}]].event 仅支持 pre_tool/post_tool，收到：{other}"
                    )));
                }
            }
            if r.command.trim().is_empty() {
                return Err(AppError::Invalid(format!(
                    "[hooks.rules[{i}]].command 不能为空"
                )));
            }
            if r.timeout_sec == 0 {
                return Err(AppError::Invalid(format!(
                    "[hooks.rules[{i}]].timeout_sec 须 ≥1"
                )));
            }
        }
        Ok(())
    }
}

/// `[retry_reflect]` 段：工具失败→结构化反思注入（adk-retry-reflect 3.1.0，item193
/// 一档采纳）。插件挂 adk-agent `enhanced-plugins` 管线 after_tool_call 钩子：工具
/// 失败结果被改写为反思提示（含错误+原参数+重试指引），模型下一轮自纠重发；成功
/// 即清计数，预算耗尽放行原错误。kill switch 惯例：false 时两生产装配点
///（agent build_agent / server-core TeamRunnerProvider）不注册插件，行为与未采纳一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct RetryReflectSection {
    /// 总开关：false 时不注册插件（反思注入全零）。
    pub enabled: bool,
    /// 同一调用点连续失败的反思注入次数上限（框架默认 3；每次注入模型侧自纠
    /// 一轮，耗尽后插件放行原错误结果——不无限重试）。拒绝类失败（审批/门控，
    /// `Forbidden`）永不注入——重复必再拒。
    pub max_retries: u32,
}

impl Default for RetryReflectSection {
    fn default() -> Self {
        Self {
            enabled: false, // 未显式开启即禁用（kill switch 默认关，写段不等于开启）
            max_retries: 3, // 与框架 RetryReflectPluginBuilder 默认对齐
        }
    }
}

impl RetryReflectSection {
    /// 装配校验：框架 builder 拒绝 `max_retries = 0`（InvalidMaxRetries），开着的
    /// 段配置 0 是配置死路，启动即拒；关着的段不校验（写段不等于开启）。
    ///
    /// # Errors
    /// `enabled=true` 且 `max_retries == 0` 时 `AppError::Invalid`。
    pub fn validate(&self) -> AppResult<()> {
        if self.enabled && self.max_retries == 0 {
            return Err(AppError::Invalid(
                "[retry_reflect] max_retries 必须 ≥ 1（框架 builder 拒绝 0 档）".to_string(),
            ));
        }
        Ok(())
    }
}

/// 装载分层配置：默认值 → TOML 文件 → `ADK_` 前缀 env 覆盖（`__` 分层）。
/// `path` 为 `None` 时尝试当前目录 `config.toml`（不存在则仅用默认 + env）。
pub fn load<'a>(path: impl Into<Option<&'a str>>) -> AppResult<AppConfig> {
    let mut fig = Figment::new();
    match path.into() {
        Some(p) => {
            if !std::path::Path::new(p).exists() {
                return Err(AppError::Invalid(format!("配置文件不存在：{p}")));
            }
            fig = fig.merge(Toml::file(p));
        }
        None => {
            let default_file = std::path::Path::new("config.toml");
            if default_file.exists() {
                fig = fig.merge(Toml::file(default_file));
            }
        }
    }
    fig = fig.merge(Env::prefixed("ADK_").split("__"));
    let mut cfg: AppConfig = fig
        .extract()
        .map_err(|e| AppError::Invalid(format!("配置装载失败：{e}")))?;
    // solo 省略段取默认：SQLite 本地 / 本地盘 / 内存 kv
    if cfg.profile == Profile::Solo {
        cfg.database.get_or_insert_with(DatabaseSection::default);
        cfg.storage.get_or_insert_with(StorageSection::default);
        cfg.kv.get_or_insert_with(KvSection::default);
    }
    Ok(cfg)
}

impl AppConfig {
    /// profile × 段交叉校验：不匹配段的组合启动报错（不静默忽略）。
    pub fn validate(&self) -> AppResult<()> {
        // subagent 段：max_depth ≤ 1（V1 单层嵌套——>1 为配置死路，随 profile 校验前置）
        self.subagent.validate()?;
        // skill 段：上限档防配置死路（内容字节区间 + 每租户数下限）
        self.skill.validate()?;
        // browser 段：引擎名收口（chrome|edge|firefox）
        self.browser.validate()?;
        // hooks 段：event 词表/必填收口
        self.hooks.validate()?;
        // retry_reflect 段：开启态 max_retries ≥ 1（框架 builder 拒 0）
        self.retry_reflect.validate()?;
        // ha 段：TTL 下限保护（接管窗口失真防护）
        self.ha.validate()?;
        // MySQL 支持已下线（owner 2026-12-31 裁定）：任何 profile 下显式拒绝并给出
        // 明确文案（不落入 profile 通用白名单报错，便于存量配置排障）
        if let Some(db) = &self.database
            && db.backend == "mysql"
        {
            return Err(AppError::Invalid(
                "数据库后端 mysql 已下线（仅支持 sqlite/postgres），请将 [database] backend 改为 postgres"
                    .into(),
            ));
        }
        match self.profile {
            Profile::Solo => {
                if let Some(db) = &self.database
                    && db.backend != "sqlite"
                {
                    return Err(AppError::Invalid(format!(
                        "profile=solo 数据库后端必须是 sqlite，实际 {}",
                        db.backend
                    )));
                }
                Ok(())
            }
            Profile::Cluster => {
                let Some(db) = &self.database else {
                    return Err(AppError::Invalid(
                        "profile=cluster 必须配置 [database]".into(),
                    ));
                };
                if db.backend != "postgres" {
                    return Err(AppError::Invalid(format!(
                        "profile=cluster 数据库后端必须是 postgres，实际 {}",
                        db.backend
                    )));
                }
                // scheduler 触发层（集群审查 M3 修复 + §⑤ 模式推广②）：cluster 态
                // schedule store 落共享库（[database] dsn），框架 schedule store 仅
                // postgres 后端——cluster 后端白名单已收窄为仅 postgres，此处由上方
                // 校验兜住（原 mysql+cluster 组合已随 MySQL 下线不复存在）。
                if self.storage.as_ref().map(|s| s.backend.as_str()) != Some("s3") {
                    return Err(AppError::Invalid(
                        "profile=cluster 存储后端必须是 s3".into(),
                    ));
                }
                if self.kv.as_ref().map(|k| k.backend.as_str()) != Some("redis") {
                    return Err(AppError::Invalid(
                        "profile=cluster kv 后端必须是 redis".into(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// 导出 JSON Schema（供编辑器校验配置文件）。
pub fn schema_json() -> String {
    serde_json::to_string_pretty(&schemars::schema_for!(AppConfig)).unwrap_or_default()
}

#[cfg(test)]
mod workspace_section_tests {
    use super::WorkspaceSection;

    /// D4 缺省（cortex 生产缺省同款）+ clamp 防御（0/超限回落默认）。
    #[test]
    fn workspace_section_defaults_and_clamps() {
        let d = WorkspaceSection::default();
        assert_eq!(d.worktree_idle_evict_secs(), 24 * 3600);
        assert_eq!(d.worktree_large_file_bytes(), 50 * 1024 * 1024);
        assert_eq!(d.worktree_branch_retain_secs(), 7 * 86400);
        assert_eq!(d.worktree_harvest_interval_secs(), 24 * 3600);
        // D9：reports 配额 v1 默认关
        assert_eq!(d.reports_max_bytes(), 0);
        assert_eq!(d.reports_retention_secs(), 0);
        // P3③：git 对象库配额默认关
        assert_eq!(d.worktree_git_quota_bytes(), 0);

        let mut c = d.clone();
        c.worktree_idle_evict_hours = 0;
        c.worktree_large_file_mb = 24 * 30 + 1;
        c.worktree_branch_retain_days = 0;
        c.worktree_harvest_interval_hours = u64::MAX;
        assert_eq!(c.worktree_idle_evict_secs(), 24 * 3600, "0 回落默认");
        assert_eq!(
            c.worktree_large_file_bytes(),
            50 * 1024 * 1024,
            "超限回落默认"
        );
        assert_eq!(c.worktree_branch_retain_secs(), 7 * 86400);
        assert_eq!(c.worktree_harvest_interval_secs(), 24 * 3600);

        // 合法在界值原样生效
        let mut v = d;
        v.worktree_idle_evict_hours = 6;
        v.worktree_large_file_mb = 10;
        v.reports_max_mb = 512;
        v.reports_retention_days = 3;
        v.worktree_git_quota_mb = 2048;
        assert_eq!(v.worktree_idle_evict_secs(), 6 * 3600);
        assert_eq!(v.worktree_large_file_bytes(), 10 * 1024 * 1024);
        assert_eq!(v.reports_max_bytes(), 512 * 1024 * 1024);
        assert_eq!(v.reports_retention_secs(), 3 * 86400);
        assert_eq!(v.worktree_git_quota_bytes(), 2048 * 1024 * 1024);
    }
}
