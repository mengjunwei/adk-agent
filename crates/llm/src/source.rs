//! 模型解析的输入契约：DB 三级解析抽象与解析结果。
use serde::{Deserialize, Serialize};
use util::AppResult;
use uuid::Uuid;

/// provider 协议（与 `llm_providers.protocol` 列同值：1 openai-compatible / 2 anthropic）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum ProviderProtocol {
    OpenAiCompatible = 1,
    Anthropic = 2,
}

impl ProviderProtocol {
    pub fn from_i16(v: i16) -> AppResult<Self> {
        match v {
            1 => Ok(Self::OpenAiCompatible),
            2 => Ok(Self::Anthropic),
            other => Err(util::AppError::Invalid(format!(
                "未知 provider 协议：{other}"
            ))),
        }
    }
    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

/// DB `capabilities.thinking` 三态（item 110 低项 2——缺键不再静默为 false）：
/// - `Enabled` / `Disabled`：建档显式标记（唯一可下发的判定输入是 `Enabled`）；
/// - `Unknown`：capabilities 列缺失或无 `thinking` 键（建档未标记，如 glm-4.6 类
///   目录外型号）。保守语义与 `Disabled` 相同（effort/thinking 计划降级 Default），
///   但解析面显式区分：`DbModelSource::binding` 对 Unknown 打 warn 记录，能力
///   消费面可据此区分「建档明确不要」与「建档没标」。
///
/// wire 零改动纪律：`wire::dto::ModelCapabilities.thinking` 仍为 bool（UI 展示面
/// 暂无法表达 unknown），本三态只落内部解析/判定链。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingCapability {
    /// 建档显式标记 true：唯一允许下发 effort/thinking 的输入。
    Enabled,
    /// 建档显式标记 false：明确不可下发。
    Disabled,
    /// 缺键（capabilities 缺失/无 thinking 键）：建档未标记，保守按不可下发。
    Unknown,
}

impl ThinkingCapability {
    /// `llm_models.capabilities` JSON → 三态（读键与运行时判定同源）。
    pub fn from_caps_json(caps: Option<&serde_json::Value>) -> Self {
        match caps
            .and_then(|c| c.get("thinking"))
            .and_then(|v| v.as_bool())
        {
            Some(true) => Self::Enabled,
            Some(false) => Self::Disabled,
            None => Self::Unknown,
        }
    }

    /// 保守布尔投影（运行时降级判定）：仅显式 `Enabled` 可下发。
    pub fn conservative_bool(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// DB `capabilities.vision` 三态（item 186 期A：与 [`ThinkingCapability`] 完全同构——
/// item 110「缺键不再静默为 false」教训复制到 vision 位）：
/// - `Enabled` / `Disabled`：建档显式标记（唯一可下发/放行的判定输入是 `Enabled`）；
/// - `Unknown`：capabilities 列缺失或无 `vision` 键（建档未标记）。保守语义与
///   `Disabled` 相同（带图 run 入口硬拒 + 防线拒绝），但解析面显式区分：`DbModelSource::binding`
///   对 Unknown 打 warn 记录，「建档明确不可视觉」与「建档没标」可区分，便于建档侧补标记。
///
/// 设计原则（item186 §5.4）：声明了才启用；未声明 = 保守不可。零本地推理约束
///（owner 2026-12-28）：视觉能力只走远程 provider（OpenAICompatible data URI /
/// Anthropic base64 图块通道），本位只是「该模型建档是否声明吃图」，与推理位置无关。
///
/// wire 零改动纪律：`wire::dto::ModelCapabilities.vision` 仍为 bool（UI 展示面
/// 暂无法表达 unknown），本三态只落内部解析/判定链。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionCapability {
    /// 建档显式标记 true：唯一允许携带图片 part 的输入。
    Enabled,
    /// 建档显式标记 false：明确不吃图。
    Disabled,
    /// 缺键（capabilities 缺失/无 vision 键）：建档未标记，保守按不可视觉。
    Unknown,
}

impl VisionCapability {
    /// `llm_models.capabilities` JSON → 三态（读键与运行时判定同源）。
    pub fn from_caps_json(caps: Option<&serde_json::Value>) -> Self {
        match caps.and_then(|c| c.get("vision")).and_then(|v| v.as_bool()) {
            Some(true) => Self::Enabled,
            Some(false) => Self::Disabled,
            None => Self::Unknown,
        }
    }

    /// 保守布尔投影（运行时门控判定）：仅显式 `Enabled` 放行图片。
    pub fn conservative_bool(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// 一次 turn 内 provider 构造与窗口治理所需的全部绑定信息。
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub model_id: Uuid,
    pub model_key: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    /// 明文 api_key（`util::crypto::envelope::open` 解出，仅在内存短暂存在，不落日志）。
    pub api_key: String,
    pub context_window: u64,
    /// thinking 能力三态（item 110 低项 2）：缺键 = `Unknown`（保守不可下发 + 解析面
    /// warn 显式记录），不再静默折叠为 false。
    pub thinking: ThinkingCapability,
    /// vision 能力三态（item 186 期A）：缺键 = `Unknown`（保守不可视觉 + 解析面
    /// warn），与 thinking 位同构。消费面：带图 run 入口硬拒 + before_model_callback
    /// 防线 + 视觉依赖工具注册门（仅 `Enabled` 放行）。
    pub vision: VisionCapability,
    pub max_output: u32,
}

/// 会话思考档位执行计划（④ thinking 接通，QA ②-1 实证口径定稿）：
/// - `Default`（未显式设置 / `"default"`）：用模型默认不带参——client 不预置 effort、
///   请求 `config.effort` 亦不设 → HTTP body 不含 `reasoning_effort` / `thinking` / `output_config`；
/// - `Off`（`"off"`）：各协议关闭思考的有效表达——OpenAICompatible 经 client
///   `OpenAIReasoningEffort::None` 下发 `"reasoning_effort": "none"`（adk-core `Effort`
///   无 Off 变体，走 client 构造参数承载 None 的官方路径）；Anthropic 经
///   `RequestAdapter` 写 `thinking: {"type": "disabled"}`（adk-anthropic 原生
///   `ThinkingConfig::Disabled`，框架 `ThinkingMode` 枚举未开放该变体而 adapter 支持）；
/// - `Level(e)`（`low`/`medium`/`high`）：client 预置对应 effort（令 `configured.is_some()`
///   成立以打开 adk-model 模型名白名单闸，glm/deepseek 等目录外 model_key 同样下发）+
///   每次请求 `before_model_callback` 写 typed `request.config.effort = Some(e)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingPlan {
    Default,
    Off,
    Level(adk_core::Effort),
}

impl ThinkingPlan {
    /// 请求级 typed `GenerateContentConfig.effort`（仅 `Level` 写；Default/Off 不写，
    /// 保证 Default body 完全不带参、Off 不被 request_posture 误开 adaptive thinking）。
    pub fn request_effort(self) -> Option<adk_core::Effort> {
        match self {
            ThinkingPlan::Level(e) => Some(e),
            ThinkingPlan::Default | ThinkingPlan::Off => None,
        }
    }
}

/// 模型来源（DB 三级解析的抽象点）。
///
/// 默认实现为 [`crate::DbModelSource`]；L3/L4 若有更强语义（缓存、灰度）可整体替换，
/// 接口反转同 audit 模式（消费方定义接口，实现在下层）。
#[async_trait::async_trait]
pub trait ModelSource: Send + Sync {
    /// 会话级覆盖模型（`sessions.model_id`；会话不属于 tenant_id 或已归档时按 None 处理）。
    async fn session_model(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<Option<Uuid>>;
    /// 全局默认模型（该租户 `llm_models.default_chat_model_id` 非 NULL 的那一行）。
    async fn global_default(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>>;
    /// 模型绑定（`llm_models` + `llm_providers`，api_key 信封解密；model 不属于 tenant_id 时报 NotFound——防跨租户枚举）。
    async fn binding(&self, tenant_id: Uuid, model_id: Uuid) -> AppResult<ResolvedModel>;
}
