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
