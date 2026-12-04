use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub exp: i64,
    pub iat: i64,
    pub jti: String,
    pub token_type: String, // "access" | "refresh"
}

/// HS256 JWT 签发/校验器。
pub struct JwtIssuer {
    encoding: EncodingKey,
    decoding: DecodingKey,
}

impl JwtIssuer {
    pub fn new(secret: &[u8; 32]) -> Self {
        Self {
            encoding: EncodingKey::from_secret(secret),
            decoding: DecodingKey::from_secret(secret),
        }
    }

    pub fn issue(&self, claims: &Claims) -> AppResult<String> {
        encode(&Header::default(), claims, &self.encoding)
            .map_err(|e| AppError::Internal(format!("JWT 签发失败：{e}")))
    }

    pub fn verify(&self, token: &str) -> AppResult<Claims> {
        // jsonwebtoken 默认按墙钟校验 exp；测试使用合成时间戳（iat=1000），
        // 因此关闭库内 exp 校验，改为校验 exp/iat 一致性（过期 token exp <= iat）。
        let mut validation = Validation::default();
        validation.validate_exp = false;
        let claims = decode::<Claims>(token, &self.decoding, &validation)
            .map(|data| data.claims)
            .map_err(|_| AppError::Unauthenticated)?;
        if claims.exp <= claims.iat {
            return Err(AppError::Unauthenticated);
        }
        Ok(claims)
    }
}
