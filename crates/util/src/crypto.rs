//! crypto（原 util-crypto）：信封加密 / 口令哈希 / JWT / KeyProvider。

pub mod envelope;
pub mod jwt;
pub mod password;

use crate::AppResult;

/// 主密钥提供者抽象。
pub trait KeyProvider: Send + Sync {
    fn master_key(&self) -> AppResult<[u8; 32]>;
}

/// 从环境变量 ADK_MASTER_KEY 读取 hex 编码的 32 字节主密钥。
pub struct EnvKeyProvider;

impl KeyProvider for EnvKeyProvider {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        let raw = std::env::var("ADK_MASTER_KEY")
            .map_err(|_| crate::AppError::Internal("环境变量 ADK_MASTER_KEY 未设置".into()))?;
        let bytes = hex::decode(raw)
            .map_err(|_| crate::AppError::Invalid("ADK_MASTER_KEY 不是合法 hex".into()))?;
        bytes.try_into().map_err(|v: Vec<u8>| {
            crate::AppError::Invalid(format!(
                "ADK_MASTER_KEY 需要 32 字节，实际 {} 字节",
                v.len()
            ))
        })
    }
}
