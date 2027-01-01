//! 对外协议 crate：REST DTO + SSE 事件枚举 + PROTOCOL_VERSION（前后端唯一类型源）。
pub mod dto;
pub mod export;
pub mod sse;

/// wire 协议版本（N-1 滚动升级协商用，设计 §4.2）。
/// 协议流程（best-practices §12.6）：加变体 = PROTOCOL_VERSION bump + capabilities
/// 新能力名 + 前端"未知 type 一律忽略"消费约定兜底（SseEvent 未标 non_exhaustive，
/// 加变体对前端穷举 match 是破坏性变更——workspace 内同步可控）。
/// v2：SseEvent 新增 `goal_updated`（goal 无人值守状态推送）。
/// v3：SseEvent 新增 `board_message_arrived`（board 实时通知协商，B4-b §9.4）。
/// v4：SseEvent 新增子代理三变体 `subagent_started`/`subagent_finished`/
/// `subagent_waiting_approval`（subagent P3 Task 4，统一全快照字段——前端无推断）。
/// skill 域（二期 skill P2）纯 REST 管理 API 无 SSE 变体——**不 bump**（skill
/// DTO 只经 REST 回读，Task 4 `protocol_version_unchanged` 反向断言锁定）。
/// v5（后端联动批 6）：新增 ApprovalResolved 变体（审批/ask 等待表 TTL 超时
/// 终态推送——超时自动拒绝 + 回放落库行 kind=approval_resolved）。
/// v6（running 状态链）：新增 `subagent_running` 变体（子代理开始执行——goal
/// worker claim 后发出，排队卡跳"运行中"的转换事件；域能力名沿用 v4 既有
/// "subagent" 不新增，ApprovalResolved 同款裁决：加变体只 bump 不加能力位）。
/// v7（组织与权限基座 Task 4.2）：MeDto（me 上下文汇总）+ 组织管理域 DTO 组 +
/// SessionDto 组织四字段（team_id/visibility/owner_user_id/my_relation）；纯
/// REST 契约变更无 SSE 变体——只 bump 不加能力位（组织域能力随各自装配上报）。
pub const PROTOCOL_VERSION: u32 = 8;

/// health capabilities 能力名常量：goal 无人值守（装配在 server-core Task 9 接线，
/// `GoalSection.enabled` 时上报；disabled 时全链零装配、capabilities 不带 goal）。
pub const CAPABILITY_GOAL: &str = "goal";
/// board 域能力名（协议 v3，B4-b §9.4：cfg.board.enabled 时上报——板工具面在；
/// 实时分派是增强，goal 未装配时 hook 缺席降级纯落板，能力位不因此收缩）。
pub const CAPABILITY_BOARD: &str = "board";
/// 子代理域能力名（协议 v4，subagent P3 Task 4：`SubagentSection.enabled` 时
/// 上报——装配门控在 server-core Task 5，enabled=false 零上报）。
pub const CAPABILITY_SUBAGENT: &str = "subagent";
/// skill 域能力名（二期 skill P2 Task 4：`SkillSection.enabled` 且装配成功时
/// 上报——常量本任务落，装配接线与 push 面在 server-core Task 5，kill switch
/// 三断面全零不上报；本域纯 REST 无 SSE 变体，PROTOCOL_VERSION 不 bump）。
pub const CAPABILITY_SKILL: &str = "skill";
/// vision 域能力名（item 186 期C1：feature `vision` 编译面 + `[vision].enabled`
/// 装配开关同时在场才上报——ImagePrivacyGuardrail 出站审计在即；纯 REST+回调
/// 域无 SSE 新变体，PROTOCOL_VERSION 不 bump）。
pub const CAPABILITY_VISION: &str = "vision";
/// 完全访问档能力位（四档审批扩展）：approval 域装配即上报——本服务器支持
/// `approvalPolicy=full_access` 档（全域自动放行 + shell 沙箱卸除直执，高危）。
/// 消费者=前端：据此渲染 ⚡ 档红色高危标识与档位选择面。health capabilities
/// 字符串数组面，纯 REST 域无 SSE 新变体，PROTOCOL_VERSION 不 bump。
/// 完全访问档能力位（QA item 254 F-B 纵深防御登记）：该档 shell 直执面 env 清洗
/// ——子进程 env 剥离 ADK 主密钥与敏感词族键（password/token/secret/api_key 等，
/// 平台密钥不属于调用方可见面；文件/网络全放行语义不变，零功能损失）。
pub const CAPABILITY_APPROVAL_FULL_ACCESS: &str = "approval_full_access";

pub use dto::{
    ApprovalDecision, AskAnswerRequest, AttachmentDto, CapabilityReport, Envelope, EventDto,
    GoalSnapshot, LoginRequest, McpServerDto, McpServerUpsert, ModelCapabilities, ModelDto,
    ModelUpsert, Page, PairingCode, ProbeResult, ProviderDto, ProviderUpsert, RunMessage,
    RunRequest, SessionDto, SessionPatch, SessionSettings, SkillDto, SteerRequest,
    SubagentDiffStats, SubagentSnapshot, TokenPair, UploadAck,
};
pub use sse::{RUN_HELD_REASON, SseEvent};
