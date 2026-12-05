//! OIDC SSO 接口预留（feature "oidc"）。V1 仅定义契约与配置，实际 IdP 对接按需落地；
//! server-core 在 oidc feature 开启且配置存在时装配实现方，否则登录仅本地账号。
use util::AppResult;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExternalIdentity {
    pub provider: String,
    pub external_id: String,
    pub raw: serde_json::Value,
}

pub trait OidcProvider: Send + Sync {
    /// 生成跳转 IdP 的授权 URL（state 由调用方生成并校验）。
    fn authorize_url(&self, state: &str) -> AppResult<String>;
    /// code 换取外部身份（写 user_identities 由 authn 装配方执行）。
    fn exchange_code(
        &self,
        code: &str,
    ) -> futures::future::BoxFuture<'static, AppResult<ExternalIdentity>>;
}
