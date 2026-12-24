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

/// 一次 turn 内 provider 构造与窗口治理所需的全部绑定信息。
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub model_id: Uuid,
    pub model_key: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    /// 明文 api_key（`util_crypto::envelope::open` 解出，仅在内存短暂存在，不落日志）。
    pub api_key: String,
    pub context_window: u64,
    pub thinking: bool,
    pub vision: bool,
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
