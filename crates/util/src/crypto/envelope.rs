use crate::{AppError, AppResult};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};

/// AES-256-GCM 信封加密：输出 = nonce(12) || ciphertext+tag。
pub fn seal(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> AppResult<Vec<u8>> {
    let cipher = Aes256Gcm::new(key.into());
    let nonce_bytes = rand_nonce();
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| AppError::ObjectStore("加密失败".into()))?;
    let mut out = nonce_bytes.to_vec();
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// 解密 seal 的输出；密文篡改 / AAD 不匹配 / 密钥错误均返回 Err。
pub fn open(key: &[u8; 32], sealed: &[u8], aad: &[u8]) -> AppResult<Vec<u8>> {
    if sealed.len() < 12 {
        return Err(AppError::Invalid("密文长度不足".into()));
    }
    let (nonce, ct) = sealed.split_at(12);
    let cipher = Aes256Gcm::new(key.into());
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| AppError::ObjectStore("解密失败（密文损坏或密钥/AAD 不匹配）".into()))
}

fn rand_nonce() -> [u8; 12] {
    use aes_gcm::aead::OsRng;
    use aes_gcm::aead::rand_core::RngCore;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    nonce
}
