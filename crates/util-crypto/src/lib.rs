//! util-crypto：信封加密 / 口令哈希 / JWT / KeyProvider。

pub mod envelope;
pub mod jwt;
pub mod password;

use util::AppResult;

/// 主密钥提供者抽象。
pub trait KeyProvider: Send + Sync {
    fn master_key(&self) -> AppResult<[u8; 32]>;
}

/// 从环境变量 ADK_MASTER_KEY 读取 hex 编码的 32 字节主密钥。
pub struct EnvKeyProvider;

impl KeyProvider for EnvKeyProvider {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        let raw = std::env::var("ADK_MASTER_KEY")
            .map_err(|_| util::AppError::Internal("环境变量 ADK_MASTER_KEY 未设置".into()))?;
        let bytes = hex::decode(raw)
            .map_err(|_| util::AppError::Invalid("ADK_MASTER_KEY 不是合法 hex".into()))?;
        bytes.try_into().map_err(|v: Vec<u8>| {
            util::AppError::Invalid(format!(
                "ADK_MASTER_KEY 需要 32 字节，实际 {} 字节",
                v.len()
            ))
        })
    }
}

/// 内部端点鉴权令牌派生（HA H3）：`sha256(domain || master_key)` 的 hex 形——
/// 各节点与 admin-cli 共持主密钥（ADK_MASTER_KEY），经固定域串派生同值令牌，
/// 主密钥本体不上线路。域串含版本（协议演进换域串即轮换令牌）。
///
/// 消费面：`/internal/cluster/*` 管理端点与 `/internal/raft/*` RPC 的
/// `x-adk-internal-token` 头校验（服务端）与附头（客户端/运维面）。
pub fn internal_endpoint_token(master_key: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"adk-internal-cluster-v1");
    hasher.update(master_key);
    hex::encode(hasher.finalize())
}

/// 令牌恒时比较（长度泄露可容忍——hex 定长 64；逐字节 XOR 折叠防内容时序侧信道）。
pub fn tokens_equal(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_token_is_deterministic_and_key_separated() {
        let k1 = [7u8; 32];
        let k2 = [8u8; 32];
        let t1 = internal_endpoint_token(&k1);
        assert_eq!(
            t1,
            internal_endpoint_token(&k1),
            "同密钥派生恒等（各节点同值前提）"
        );
        assert_ne!(t1, internal_endpoint_token(&k2), "异密钥派生必异");
        assert_eq!(t1.len(), 64, "sha256 hex 定长 64");
        assert!(tokens_equal(&t1, &t1), "恒时比较自等");
        assert!(
            !tokens_equal(&t1, &internal_endpoint_token(&k2)),
            "恒时比较异值判否"
        );
    }
}
