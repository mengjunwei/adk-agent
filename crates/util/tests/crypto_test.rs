#![cfg(feature = "crypto")]
use util::crypto::envelope::{open, seal};
use util::crypto::jwt::{Claims, JwtIssuer};
use util::crypto::password::{hash_password, verify_password};
use util::crypto::{EnvKeyProvider, KeyProvider};

fn key() -> [u8; 32] {
    [7u8; 32]
}

#[test]
fn envelope_roundtrip_and_tamper() {
    let sealed = seal(&key(), b"secret-api-key", b"aad:mcp_servers").unwrap_or_default();
    assert_ne!(&sealed[..], b"secret-api-key");
    let plain = open(&key(), &sealed, b"aad:mcp_servers").unwrap_or_default();
    assert_eq!(plain, b"secret-api-key");
    // 篡改密文必须失败
    let mut bad = sealed.clone();
    bad[0] ^= 0xFF;
    assert!(open(&key(), &bad, b"aad:mcp_servers").is_err());
    // AAD 不匹配必须失败
    assert!(open(&key(), &sealed, b"aad:other").is_err());
}

#[test]
#[allow(unsafe_code)]
fn env_key_provider_parses_hex() {
    // SAFETY：测试进程内设置环境变量，仅此测试二进制可见
    unsafe { std::env::set_var("ADK_MASTER_KEY", "0102".repeat(16)) };
    let kp = EnvKeyProvider;
    let k = kp.master_key().unwrap_or([0u8; 32]);
    assert_eq!(k[0], 0x01);
    assert_eq!(k[31], 0x02);
}

#[test]
fn password_hash_verify() {
    let h = hash_password("correct horse").unwrap_or_default();
    assert!(verify_password(&h, "correct horse").unwrap_or(false));
    assert!(!verify_password(&h, "wrong").unwrap_or(true));
}

#[test]
fn jwt_issue_verify_and_expiry() {
    let issuer = JwtIssuer::new(&key());
    // 真实墙钟时间戳：verify 按当前时间校验 exp
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    let claims = Claims {
        sub: "user-1".into(),
        iat: now,
        exp: now + 60,
        jti: "j-1".into(),
        token_type: "access".into(),
    };
    let token = issuer.issue(&claims).unwrap_or_default();
    assert!(issuer.verify(&token).is_ok());
    let expired = Claims {
        sub: "user-1".into(),
        iat: now,
        exp: now - 1,
        jti: "j-2".into(),
        token_type: "access".into(),
    };
    let t2 = issuer.issue(&expired).unwrap_or_default();
    assert!(issuer.verify(&t2).is_err());
}
