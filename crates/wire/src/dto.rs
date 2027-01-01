//! REST DTO 全集（设计 §4.1 端点表的请求/响应体）。
//! 约定：id/时间戳一律 String（RFC3339 / UUID 字符串），前端零二次转换；
//! serde camelCase 与 ts-rs camelCase 同步（ts-rs serde-compat 默认开启，跟随 serde 属性）。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

/// 统一成功/失败信封：`{code, message, data}`（设计 §4.1）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct Envelope<T> {
    pub code: i32,
    pub message: String,
    pub data: T,
}

impl<T> Envelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: 0,
            message: "ok".into(),
            data,
        }
    }
    pub fn err(envelope: ErrorEnvelope) -> Envelope<ErrorEnvelope> {
        // 先克隆 message 再移动 envelope，避免部分移动（语义与 brief 一致）
        let message = envelope.message.clone();
        Envelope {
            code: envelope.code,
            message,
            data: envelope,
        }
    }
}

/// 增量游标分页（设计 §2.1 规范 9：回放一律增量游标）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

// ---- 会话域 ----

/// 全局默认值（B 档定稿，PM 初拍）：思考等级=中、审批策略=按需确认——
/// 会话未显式设置时的实际生效基准（effective* 回显源；运行时消费链下一批接入）
pub const DEFAULT_THINKING_LEVEL: &str = "medium";
pub const DEFAULT_APPROVAL_POLICY: &str = "ask_when_needed";

/// approvalPolicy 枚举白名单（写侧校验与运行时/回显读侧共用）。
///
/// 四档审批策略（Composer 对齐 Claude Code 权限模式）+ 一个遗留档，全部合法存量值：
///
/// | Composer 档 | 枚举值 | 语义 | Claude Code 对应 |
/// |---|---|---|---|
/// | 请求批准✋ | `ask_when_needed`（默认） | 显式 Allow 规则/standing 直放、显式 Deny 恒拒，其余挂确认卡 | default |
/// | 接受编辑📝 | `accept_edits` | 文件写域（`write_file`/`edit_file`）自动放行（审计照落 `{label}.auto_approved`）；Shell/Subagent/MCP/URL/动作域照 `ask_when_needed`（显式 Allow/Deny 规则仍生效） | acceptEdits |
/// | 替我批准👤 | `auto_approve` | 全域自动放行 + **沙箱保留**（shell 仍经沙箱执行器全程受限执行）；显式 Deny 恒拒 | （无精确对应；介于 acceptEdits 与 bypassPermissions 之间） |
/// | 完全访问⚡ | `full_access` | 全域自动放行 + **沙箱卸除**（shell 不经沙箱 enforcer 直执，见下安全语义）；显式 Deny 恒拒；capability 显式上报（前端红色高危标识） | bypassPermissions |
/// | （遗留档） | `always_confirm` | 每次必挂卡（压制显式 Allow 规则与 standing，唯 Deny 恒拒）——存量合法值保留，不映射 Composer 四档 | （无对应） |
///
/// 全档通用安全不变量（安全优先，任何档位不改写显式规则）：
/// - **显式 Deny 规则恒拒**（shell_rules action=deny 与命名空间 Deny）——含 `full_access`
///   在内的所有档位一律尊重，档位只放宽「未命中规则时的默认动作」，绝不覆盖显式拒绝；
/// - **审批旁路 ≠ 审计旁路**：所有档位的自动放行都落 `{label}.auto_approved` 审计行
///   （`policy_ref=policy:{档}`），`full_access` 不例外；
/// - **cwd 允许根校验恒在**：`full_access` 直执面同样先解析 cwd 于允许根集合内，
///   越界一律执行前拒绝（防路径逃逸误操作跨工作区）。
///
/// `full_access` 沙箱卸除的安全语义（高危档）：shell 子进程不再经沙箱 enforcer
/// （Windows restricted-token/Low 完整性/Job 收束、Unix Seatbelt/bubblewrap），
/// 以服务进程常规权限直执并继承完整环境。安全理由：沙箱 enforcer 的约束上限本就是
/// 服务进程自身权限（受限令牌不会高于父进程）——卸除不产生特权提升，只移除误操作
/// 拦截面与环境白名单摩擦；补偿控制 = 用户显式选择（UI 红色标识 + capability
/// `approval_full_access` 上报）+ 显式 Deny 恒拒 + cwd 允许根 + 全量审计。该档
/// 语义对齐 Claude Code `bypassPermissions`（Skip all permission prompts）。
pub const APPROVAL_POLICY_VALUES: [&str; 5] = [
    "auto_approve",
    "ask_when_needed",
    "always_confirm",
    "accept_edits",
    "full_access",
];

/// thinkingLevel 枚举白名单（写侧枚举校验与运行时/回显读侧共用）。
pub const THINKING_LEVEL_VALUES: [&str; 5] = ["default", "off", "low", "medium", "high"];

pub fn is_valid_approval_policy(s: &str) -> bool {
    APPROVAL_POLICY_VALUES.contains(&s)
}

pub fn is_valid_thinking_level(s: &str) -> bool {
    THINKING_LEVEL_VALUES.contains(&s)
}

/// 该档位是否对「未被显式规则拦截的 Ask」**全域**自动放行（替我批准 / 完全访问）。
/// 档位分流单一源：MCP/子代理/文件写门控包装与 shell/URL/动作包装共读此谓词，
/// 防回显与执行分裂。
pub fn policy_auto_all(policy: &str) -> bool {
    matches!(policy, "auto_approve" | "full_access")
}

/// 该档位是否对**文件写域**（`write_file`/`edit_file`，GatingDomain::FileWrite）
/// 自动放行：接受编辑档仅放开文件写域；替我批准/完全访问全域放开（含文件写）；
/// 其余档位不放开。消费点 `tools::gating::GatedTool`（域感知分流）。
pub fn policy_auto_file_writes(policy: &str) -> bool {
    matches!(policy, "auto_approve" | "full_access" | "accept_edits")
}

/// 会话审批策略唯一解析入口（运行时 `session_approval_policy` 与 DTO
/// `effectiveApprovalPolicy` 必须共用，防回显与执行分裂）：
/// - 规范键 `approvalPolicy` 存在时只认它（`null`/非法值回默认，绝不穿透到旧 snake 键）；
/// - 规范键缺席时兼容存量 `approval_policy`（仅合法枚举值才采纳）；
/// - 非法字符串一律回退默认 `ask_when_needed`。
pub fn resolve_approval_policy(settings: &serde_json::Value) -> String {
    if let Some(v) = settings.get("approvalPolicy") {
        return match v.as_str().filter(|s| is_valid_approval_policy(s)) {
            Some(s) => s.to_string(),
            None => DEFAULT_APPROVAL_POLICY.to_string(),
        };
    }
    if let Some(v) = settings
        .get("approval_policy")
        .and_then(|v| v.as_str())
        .filter(|s| is_valid_approval_policy(s))
    {
        return v.to_string();
    }
    DEFAULT_APPROVAL_POLICY.to_string()
}

/// 会话思考等级显式有效值（DTO 回显与运行时思考计划唯一取值源，防回显与执行分裂）：
/// - 规范键 `thinkingLevel` 存在时只认它（`null`/非法值返回 None，绝不穿透到旧 snake 键）；
/// - 规范键缺席时兼容存量 `thinking_level`（仅合法枚举值才采纳）；
/// - 合法值含 `default` 原样返回（`default` = 模型默认不带参）。
pub fn explicit_thinking_level_value(settings: &serde_json::Value) -> Option<&str> {
    if let Some(v) = settings.get("thinkingLevel") {
        return v.as_str().filter(|s| is_valid_thinking_level(s));
    }
    settings
        .get("thinking_level")
        .and_then(|v| v.as_str())
        .filter(|s| is_valid_thinking_level(s))
}

/// `effectiveThinkingLevel` 读侧解析（与运行时 `explicit_thinking_level` 同源）：
/// 显式合法值（含 `default`）优先；缺省/`null`/存量非法值回退全局默认档 `medium`
/// （`DEFAULT_THINKING_LEVEL`，不回写显式键）。
pub fn resolve_thinking_level(settings: &serde_json::Value) -> String {
    explicit_thinking_level_value(settings)
        .unwrap_or(DEFAULT_THINKING_LEVEL)
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SessionDto {
    pub id: String,
    pub title: String,
    pub model_id: Option<String>,
    pub settings: Option<SessionSettings>, // 会话级覆盖项（结构化形态，phase4/5 按此消费）
    /// 思考等级生效值（B 档契约：显式值优先，否则全局默认 medium）——只读回显，
    /// **不回写 settings 显式字段**（PATCH 全字段替换不固化默认）
    pub effective_thinking_level: String,
    /// 审批策略生效值（B 档契约：显式值优先，否则全局默认 ask_when_needed）——
    /// 只读回显，同上不回写
    pub effective_approval_policy: String,
    pub source: i32, // 1 web / 2 desktop / 3 api
    pub fork_session_id: Option<String>,
    pub fork_ordinal: Option<i64>,
    pub last_active_at: String,
    pub created_at: String,
    // 组织与权限基座（Task 4.2）：会话归团队 + 可见性 + 属主 + 观察者关系
    pub team_id: String,
    /// 1 团队可见 / 2 私有（owner + 显式授权）
    pub visibility: i32,
    pub owner_user_id: String,
    /// 观察者相对本会话的关系："owner" | "admin" | "editor" | "viewer" | ""
    pub my_relation: String,
    /// 所属项目（P2 决策①必选语义：每会话必挂——存量经迁移回填团队默认项目）。
    /// `#[serde(default)]` 保旧客户端反序列化兼容；纯 REST 增量不 bump PROTOCOL_VERSION。
    #[serde(default)]
    pub project_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SessionPatch {
    pub title: Option<String>,
    pub model_id: Option<String>,
    pub settings: Option<serde_json::Value>,
    /// 项目换挂（P2 决策①必选语义：只能换挂，摘除语义消失）。None/缺失 = 不动；
    /// Some(uuid) = 换挂目标项目（目标不存在/异团队 → 404 防探测，路由层校验）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// 会话级运行设置覆盖项（JSON 形态即 SessionPatch.settings 的结构化定义，供前端设置页读写）。
/// 全字段可选：None 表示该项回落到全局默认（模型走三级解析，审批/沙箱策略由计划 4 域服务定稿取值域）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SessionSettings {
    pub model_id: Option<String>, // 覆盖模型 id（UUID 字符串，与 SessionDto.model_id 同形态）
    /// 绑定供应商（批4a-v2 决策①**必填**——会话选供应商本体，解析链以列 provider_id
    /// 为一级锚；协议 v8：必填属破坏性演进，零存量窗口一次到位）。API 面「必填」由
    /// 路由层执行（缺字段 422 / null 400）；`#[serde(default)]` 保存储/内部序列化
    /// 容忍空串（防存量 JSON 反序列化失败）。
    #[serde(default)]
    pub provider_id: String,
    /// 任务类型（批4a-v2 能力自动路由信号，受控五值：complex / vision / compaction /
    /// simple / general 默认；general = 不路由走供应商默认锚）。
    #[serde(default)]
    pub task_type: Option<String>,
    pub thinking_level: Option<String>, // "default"/"off"/"low"/"medium"/"high"（思考预算档位）
    pub approval_policy: Option<String>, // 审批策略（取值域由计划 4 审批域定稿）
    pub sandbox_mode: Option<String>,   // 沙箱模式（取值域由计划 4 沙箱域定稿）
}

// ---- 运行域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RunMessage {
    pub role: String, // "user" | "assistant"
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RunRequest {
    #[serde(default)]
    pub messages: Vec<RunMessage>,
    #[serde(default)]
    pub attachments: Vec<String>, // UploadAck.id 引用
    #[serde(default)]
    pub model_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SteerRequest {
    pub content: String,
    /// 运行中补图（item 186 期B B3 steer 多模态）：UploadAck.id 引用列表（与
    /// RunRequest.attachments 同形态——上传先行、run 引用 id）。加字段非破坏
    /// 不 bump PROTOCOL_VERSION（旧客户端缺字段 → serde default 空数组）。
    #[serde(default)]
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ApprovalDecision {
    /// 审批寻址键（双寻址，终审 F1 修复）：优先 function_call_id（SSE
    /// approval_requested.functionCallId，桥登记 pending 同键），未命中回落
    /// request_id（桥登记的 UUID 键，旧客户端兼容）。http-api 侧解析（run.rs approve）。
    pub approval_id: String,
    pub approved: bool,
    pub note: Option<String>,
    /// 审批卡"记住该规则"（登记项 2）：approved=true 且 remember=true 时，approve
    /// 端点以等待项 preview 的 command 落一条 standing 常驻规则（fingerprint=NULL +
    /// prefix_digest，对照 standing approvals 既有行形态）。缺省 None = 不落（旧
    /// 客户端兼容）；deny 路径忽略本字段。
    #[serde(default)]
    pub remember: Option<bool>,
    /// 记住规则的粒度选择（后端联动批 1：cortex 对齐面板——tokens 前缀单选 +
    /// 作用域两档）。与 `remember_tokens` 成对出现：Some 时覆盖 `remember` 布尔
    /// 语义（整条命令前缀）为**结构化粒度**——tokens 必须是等待项命令的词前缀
    /// 且经 offered-only 复核（tools::suggestion::validate_remember_prefix），
    /// 失格即拒绝落规则（单次批准已生效）。缺省 None = 旧客户端布尔路径兼容。
    #[serde(default)]
    pub remember_tokens: Option<Vec<String>>,
    /// 记住规则的作用域（后端联动批 1）：`"user"` = 长期（所有会话，scope=0 +
    /// ZERO_SESSION 哨兵）/ `"session"` = 仅本会话（scope=1 + 真实 session_id——
    /// approval_rules 既有列与 standing_allow 查询过滤同源）。缺省 None = 跟随
    /// 布尔路径的常驻语义（scope=0）；deny 路径忽略。
    #[serde(default)]
    pub remember_scope: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AskAnswerRequest {
    pub approval_id: String, // 与审批共用幂等键语义
    pub answer: String,
}

/// shell 审批「总是允许」前缀建议（后端联动批 1：cortex 对齐面板——offered-only
/// 下发面）。`ApprovalRequested.suggestions` 元素：tokens 为词级前缀候选（前 2 词
/// / 前 1 词两档），runs_scripts 标志前缀会执行项目脚本（UI 警示行）。生成与
/// 落库复核同源 tools::suggestion（单一权威——前端建议面板只呈现不下裁决，
/// approve 回传 tokens 经服务端复核）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ApprovalSuggestion {
    /// 前缀 token 序列（词级，防 `cargo testx` 伪造匹配）
    pub tokens: Vec<String>,
    /// 前缀会执行项目脚本（脚本内容变化不在规则覆盖内——UI 警示行）
    pub runs_scripts: bool,
}

// ---- 认证域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

/// 桌面端首次配对码（code 一次性展示与校验，expires_in_secs 为有效期秒数；签发/校验由计划 4 认证域实现）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PairingCode {
    pub code: String,
    pub expires_in_secs: u64,
}

// ---- 模型域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProviderDto {
    pub id: String,
    /// 归属团队（QA-DEF-P3-GLOBALVIEW 二期：聚合列表行内归属标注；#[serde(default)]
    /// 兼容既有消费面——团队域路由行同样携带）
    #[serde(default)]
    pub team_id: String,
    pub name: String,
    pub protocol: i32, // 1 openai-compatible / 2 anthropic
    pub base_url: String,
    pub key_suffix: String,
    pub enabled: bool,
    /// 行级关系信号（批4a QA-DEF-P2-01 根治）："owner" | "editor" | "viewer" | ""
    /// ——前端按钮显隐按 manage 码 ∨ 属主 ∨ editor（§4.1 矩阵的行级面）。
    #[serde(default)]
    pub my_relation: String,
    /// 属主（SessionDto.ownerUserId 同形态先例）。
    #[serde(default)]
    pub owner_user_id: String,
    /// 1 团队可见 / 2 私有（可见性回读——防「保存即下发默认值」的静默放大复发）。
    #[serde(default)]
    pub visibility: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProviderUpsert {
    pub name: String,
    pub protocol: i32,
    pub base_url: String,
    pub api_key: Option<String>, // 写入前经 KeyProvider 加密，响应永不回显
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ModelCapabilities {
    pub context_window: u64,
    pub thinking: bool,
    pub vision: bool,
    pub max_output: u64,
    /// 用途标签受控词表（批4a；零迁移存 capabilities JSON）。取值域：
    /// "complex"（复杂推理）/ "vision"（视觉）/ "compaction"（压缩摘要）/
    /// "simple"（简单任务）。`#[serde(default)]` 旧数据兼容（无 tags → 空数组）；
    /// 写入校验（受控词表外 1001）在 http-api upsert 路由。
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ModelDto {
    pub id: String,
    pub provider_id: String,
    pub model_key: String,
    pub display_name: String,
    pub capabilities: ModelCapabilities,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ModelUpsert {
    pub provider_id: String,
    pub model_key: String,
    pub display_name: String,
    pub capabilities: ModelCapabilities,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProbeResult {
    pub ok: bool,
    pub message: String,
    pub models: Vec<String>,
}

// ---- MCP 域 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct McpServerDto {
    pub id: String,
    /// 归属团队（QA-DEF-P3-GLOBALVIEW 二期聚合面，同 ProviderDto 口径）
    #[serde(default)]
    pub team_id: String,
    pub slug: String,
    /// 显示名（中文名称批：列表主列展示，创建必填；存量回填=slug）
    pub display_name: String,
    pub transport: i32, // 1 stdio / 2 http
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env_mask: Vec<String>, // 脱敏后的展示键值（真实值加密存库）
    pub base_url: Option<String>,
    pub headers_mask: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct McpServerUpsert {
    pub slug: String,
    pub transport: i32,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>, // 落库前加密
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>, // 落库前加密
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

// ---- 上传与事件回放 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct UploadAck {
    pub id: String,
    pub kind: i32, // 1 image / 2 doc / 3 file
    pub mime: String,
    pub size: i64,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct EventDto {
    pub ordinal: i64,
    pub kind: String, // snake_case 事件种类（与 SSE 落库 kind 同名）
    pub role: Option<i32>,
    pub text: Option<String>,
    pub meta: Option<serde_json::Value>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub created_at: String,
}

// ---- goal 域（二期 goal 无人值守，协议 v2） ----

/// goal 快照（goals 表唯一事实源的只读投影）。前端经 REST GET 回读与 SSE
/// `GoalUpdated` 两个入口消费同一形态；goal 不落 session_events。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GoalSnapshot {
    pub goal_id: String,
    pub session_id: String,
    /// 目标文本（域层校验长度上限 4096）
    pub objective: String,
    /// 五态 snake_case：`"active" | "paused" | "blocked" | "budget_limited" | "complete"`
    pub status: String,
    /// 置 paused 原因（无人值守轮遇审批存触发命令文本；恢复 active 时清空）
    pub pause_reason: Option<String>,
    /// 跨轮 token 预算上限；None = 不限
    pub token_budget: Option<i64>,
    /// 跨轮累计 token 用量（数据源 = 事件流 usage）
    pub tokens_used: i64,
    /// 续跑轮序号（幂等键成分，非租约语义）
    pub run_seq: i64,
    /// 连续空转轮数（达阈值置 blocked）
    pub consecutive_empty_runs: i16,
    /// 累计活跃秒数（active 段精确计量 = 结账累计段 + 在途段；暂停/阻塞/预算
    /// 耗尽/完成期不计入——GoalBar 已用时长数据源。加字段非破坏：旧客户端
    /// 未知字段忽略，不 bump PROTOCOL_VERSION。0 = 存量行无计量数据）
    pub time_used_seconds: i64,
    /// 时间一律 RFC3339 字符串（wire 既有口径）
    pub created_at: String,
    pub updated_at: String,
}

/// 子代理状态快照（协议 v4，subagent P3 Task 4；GoalSnapshot 同款裁决——
/// 不落 session_events，`subagent_launches`+`adk_runs` 事实源，前端重进经 GET
/// 回读兜底；result/error 经 1024B clip 截断——SSE 不透原文）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SubagentSnapshot {
    pub id: String,
    /// 父会话认知的名字（start 时命名，跨轮稳定）
    pub name: String,
    /// 运行的 agent（target 记录值）
    pub agent: String,
    /// 七态 camelCase 串（框架 `SubagentStatus::as_str()`）："queued" | "running"
    /// | "waitingForHuman" | "parked" | "completed" | "failed" | "cancelled"
    pub status: String,
    /// 会话启动方式（框架 `SubagentMode::as_str()`）："fresh" | "fork"——fork =
    /// 父会话历史复制（fork Task 4）。加字段非破坏：v4 内扩展恒写入、不 bump
    /// PROTOCOL_VERSION，旧客户端未知字段忽略；不加 `#[serde(default)]`。
    pub mode: String,
    /// 子会话（`subagent-{id}` 隔离形态）
    pub session_id: String,
    /// 发起方父会话
    pub parent_session_id: String,
    /// 父链深度（V1 单层恒 1）
    pub depth: u32,
    /// 已执行轮数（首轮 + follow-up）
    pub runs: u32,
    /// 首轮任务文本
    pub task: String,
    /// 最近一轮最终答案预览（1024B clip；None = 未完成或无产出）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    /// 最近一轮失败/取消原因预览（1024B clip；None = 无失败）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_preview: Option<String>,
    /// 子会话工具调用数（后端联动批 5：子会话 session_events 统计派生——业务行
    /// TOOL_CALL/TOOL_RESULT 与 codec 行 FunctionCall/FunctionResponse 双形态同
    /// 口径；None = 子会话事件查询缺席（回读面降级）。加字段非破坏）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u64>,
    /// 当前执行的工具（最近一个未配对 result 的 call——"name: 参数摘要"形态；
    /// None = 无在途工具。参照实现 ChildAgentCard「当前: xxx」同语义）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    /// 写文件工具变更统计（diffStats：唯一文件数/加行/删行——参照实现 live
    /// diffstat 同形态；None = 无写文件产出或查询缺席）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<SubagentDiffStats>,
    /// 是否回报父会话（start 时指定）
    pub notify_parent: bool,
    /// 时间一律 RFC3339 字符串（wire 既有口径）
    pub created_at: String,
    pub updated_at: String,
}

/// 子代理变更统计（后端联动批 5：写文件工具 diff 的 live diffstat 三元组）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SubagentDiffStats {
    /// 唯一变更文件数（写文件工具的 path 去重）
    pub files: u64,
    /// 加行累计（diff 文本 '+' 行数，排除 '+++' meta 行）
    pub additions: u64,
    /// 删行累计（diff 文本 '-' 行数，排除 '---' meta 行）
    pub deletions: u64,
}

// ---- skill 域（二期 skill P2 Task 4；纯 REST 无 SSE 变体——PROTOCOL_VERSION 不动） ----

/// skill 管理列表投影（skills 表行的只读摘要）。**无 content 全文**——全文走
/// GET `/api/skills/{id}/content` 专用回读；映射函数落 skill crate（admin.rs
/// `to_dto`——wire 保持纯协议 crate，subagent P3 同款裁决）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SkillDto {
    pub id: String,
    /// 归属团队（QA-DEF-P3-GLOBALVIEW 二期聚合面，同 ProviderDto 口径）
    #[serde(default)]
    pub team_id: String,
    /// frontmatter name（[a-z0-9-]{1,64}——框架校验即路径安全边界）
    pub slug: String,
    /// 显示名（中文名称批：列表主列展示，创建必填；存量回填=slug）
    pub display_name: String,
    /// frontmatter version（可空）
    pub version: Option<String>,
    /// frontmatter 必填 description
    pub description: String,
    pub tags: Vec<String>,
    /// 激活期 allowed-tools 解析声明（工具面动态，安装期仅警告不拒绝）
    pub allowed_tools: Vec<String>,
    /// true = 仅显式调用（frontmatter trigger 透传）
    pub trigger_only: bool,
    /// 内置保护（拒删/拒禁用——V1 无内置数据但语义先行）
    pub builtin: bool,
    /// 启停：禁用删物化目录、表行保留
    pub enabled: bool,
    /// 来源插件 id（可空：仅插件携带安装的技能非空，跟随插件启停与卸载联动）
    #[serde(default)]
    pub plugin_id: Option<String>,
    /// 时间一律 RFC3339 字符串（wire 既有口径）
    pub created_at: String,
    pub updated_at: String,
}

// ---- 上下文容量面板（SSE context_usage 内嵌 breakdown；加字段非破坏不 bump） ----

/// 七桶分解条目（随 SSE `context_usage` 下发）：source 为后端稳定 key（前端按
/// source 映射中文文案与配色），chars 为请求前本地测量的字符数——**占比按字符数**
/// 与 token 占用（used/window，provider usage）是两套并存口径。
/// 加字段非破坏：旧客户端未知字段忽略（SubagentSnapshot 同款裁决）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ContextBreakdownItem {
    /// 桶 key："system_prompt" | "meta_user_context" | "skills" | "tool_prompt"
    /// | "system_tool_schemas" | "mcp_tool_schemas" | "messages"（前后端同源对齐）
    pub source: String,
    /// 该桶字符数（0 = 桶在但无内容）
    pub chars: u64,
}

// ---- 健康 ----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct CapabilityReport {
    pub status: String,
    pub version: String,
    pub capabilities: Vec<String>, // 能力名与 feature 名一一对应（设计 §4.1）
}

// ---- 组织与权限域（组织与权限基座 Task 4.2）----

/// `GET /api/auth/me` 的汇总契约（前端菜单/路由/按钮显隐唯一数据源）：
/// user 全局身份、is_platform_admin 平台位、tenants[]（各带租户作用域权限集）、
/// teams[]（各带合并后的团队作用域权限集——租户角色码 ∪ 团队角色码）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MeDto {
    pub user: MeUser,
    pub is_platform_admin: bool,
    pub tenants: Vec<MeTenant>,
    pub teams: Vec<MeTeam>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MeUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MeTenant {
    pub id: String,
    pub name: String,
    pub role_code: String,
    pub role_name: String,
    pub perms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MeTeam {
    pub id: String,
    pub tenant_id: String,
    pub tenant_name: String,
    pub name: String,
    pub role_code: String,
    pub role_name: String,
    pub perms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TenantDto {
    pub id: String,
    pub name: String,
    pub created_at: String,
    /// 1 启用 / 0 停用（迁移 17；删除=硬删行级消失，无归档态）
    pub status: i16,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TeamDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub created_at: String,
    pub archived_at: Option<String>,
}

/// 成员行（租户成员 / 团队成员同形——role_* 为该作用域内角色）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemberDto {
    pub user_id: String,
    pub username: Option<String>,
    pub display_name: String,
    pub role_id: String,
    pub role_code: String,
    pub role_name: String,
    pub joined_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RoleDto {
    pub id: String,
    pub code: String,
    pub name: String,
    /// 1 租户级 / 2 团队级（RoleScope）
    pub scope: i32,
    /// 团队锚（E 件归属标注 ③）：null = 租户全域（存量语义，任意团队可挂）；
    /// 非空 = 锚定该团队（仅该团队可挂此角色）
    pub team_id: Option<String>,
    pub builtin: bool,
    pub menu_perms: Vec<String>,
    pub resource_perms: Vec<String>,
}

/// 权限目录项（perm-tree 回读；kind 1 菜单 / 2 资源；scope "platform" | "tenant" |
/// "team"——目录外历史码为 null；parentId 为树形展示的上级码，根码 null）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PermItemDto {
    pub code: String,
    /// 上级码 id（树形展示面）；根码 / 无父码为 null
    pub parent_id: Option<String>,
    pub kind: i32,
    /// 目录内码的作用域；目录外历史码（升级库存量）为 null
    pub scope: Option<String>,
}

/// 账号行内租户摘要（E 件归属标注 ⑤：id+name 最小投影——展示面）
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AccountTenantRef {
    pub id: String,
    pub name: String,
}

/// 平台账号行（users 全局化后；disabled = disabled_at 非空投影）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AccountDto {
    pub id: String,
    pub username: Option<String>,
    pub display_name: String,
    pub is_platform_admin: bool,
    pub disabled: bool,
    pub created_at: String,
    /// 行内租户归属摘要（E 件归属标注 ⑤）：团队成员行并集派生租户 ∪ 创建者锚
    /// 租户（QA-DEF-P3-RBAC 派生模型），distinct 按 id；无任何归属为空数组
    pub tenants: Vec<AccountTenantRef>,
}

/// 资源授权行（grants 回读；relation "viewer" | "editor"）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GrantDto {
    pub user_id: String,
    pub username: Option<String>,
    pub display_name: String,
    pub relation: String,
}

/// 资源授权批量写入体（PUT 共享端点）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ResourceGrantBody {
    pub grants: Vec<GrantEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GrantEntry {
    pub user_id: String,
    /// "viewer" | "editor"
    pub relation: String,
}

/// 资源可见性切换体（1 团队可见 / 2 私有）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct VisibilityBody {
    pub visibility: i16,
}

// ---- 项目域（P2 项目域批 2；纯 REST 无 SSE 变体——PROTOCOL_VERSION 不动） ----

/// 项目投影（projects 表行）。删除 = 硬删（2026-12-20 owner 裁定，无归档态）；
/// 同团队名唯一（UNIQUE(team_id, name)）、跨团队同名天然隔离。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: String,
    pub tenant_id: String,
    pub team_id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

// ---- 插件域（QA-DEF-P3-PLUGIN 批 1 骨架）----

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PluginDto {
    pub id: String,
    #[serde(default)]
    pub team_id: String,
    pub name: String,
    pub version: String,
    /// 显示名（cortex 形状：默认=name）
    pub display_name: String,
    pub description: String,
    /// 来源格式（agent-plugins/codex/claude/cursor/codebuddy）
    pub source_format: String,
    /// 1 启用 / 0 停用（插件级启停先行）
    pub status: i32,
    pub owner_user_id: String,
    /// 插件包含 MCP server 配置（mcp.json 存在）
    pub has_mcp: bool,
    /// manifest SHA256 hex（换包检测）
    pub manifest_digest: String,
    /// 当前归属本插件的技能行数（DB 实时计数）
    #[serde(default)]
    pub skills_count: u32,
    /// 当前归属本插件的 MCP server 行数（DB 实时计数）
    #[serde(default)]
    pub mcp_count: u32,
    pub installed_at: String,
    pub updated_at: String,
}

// ---- 附件/产物库域（item 316 G7；纯 REST 只读面，无 SSE 变体——PROTOCOL_VERSION 不动） ----

/// 附件/产物库投影（item 316 G7）。纯 REST 只读 DTO；下载通道 = 既有
/// `GET /api/files/{id}`（Bearer），**不含 URL/objectKey**（不暴露存储路径）。
/// 字段口径：
/// - `filename`：展示名（`display_name` ∨ 对象 key 末段，存量行）；
/// - `sessionId/sessionTitle`：绑定会话（**仅当该会话 ∈ 请求者可读会话集时填充**，
///   防探测）；`teamId`：行 `team_id` ∨ 绑定会话 `team_id`（会话可读才参与）；
/// - `contextSessionId/contextSessionTitle`：协作可见时命中的可读会话（仅可读会话
///   填充；展示/跳转用，不接过滤）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AttachmentDto {
    pub id: String,
    /// 1 image / 2 doc / 3 file（attachments.kind，同 UploadAck.kind）
    pub kind: i32,
    pub mime: String,
    /// 字节数（i64，TS bigint——前端 Number() 转换，同 UploadAck）
    pub size: i64,
    /// 展示名：display_name（sanitize 后原名）∨ 对象 key 末段（存量行）
    pub filename: String,
    /// sha256 hex
    pub digest: String,
    pub created_at: String,
    pub tenant_id: String,
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_title: Option<String>,
    /// 0 unknown(存量) / 1 upload / 2 vision artifact / 3 workspace artifact / 4 framework artifact
    #[serde(default)]
    pub origin: i32,
    pub owner_user_id: String,
    /// 协作可见时命中的可读会话（仅可读会话填充；展示用）
    #[serde(default)]
    pub context_session_id: Option<String>,
    #[serde(default)]
    pub context_session_title: Option<String>,
}
