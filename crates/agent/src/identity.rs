//! 身份映射：tenant_id/owner_user_id/session_id → adk AdkIdentity（§5 生命周期）。
use adk_core::AdkIdentity;
use util::{AppError, AppResult};
use uuid::Uuid;

/// app_name = tenant_id、user_id = owner_user_id、session_id = 会话 UUID 的字符串形式。
///
/// 镜像 `AppName::new`/`UserId::new`/`SessionId::new` 带校验并返回
/// `Result<Self, IdentityError>`；UUID 字符串恒合法，但签名上仍按信任边界
/// 处理，非法时归 1001（INVALID_PARAM）。
pub fn identity_of(
    tenant_id: Uuid,
    owner_user_id: Uuid,
    session_id: Uuid,
) -> AppResult<AdkIdentity> {
    let app_name = adk_core::identity::AppName::new(tenant_id.to_string())
        .map_err(|e| AppError::Invalid(format!("tenant_id 非法身份串：{e}")))?;
    let user_id = adk_core::identity::UserId::new(owner_user_id.to_string())
        .map_err(|e| AppError::Invalid(format!("owner_user_id 非法身份串：{e}")))?;
    let session_id = adk_core::identity::SessionId::new(session_id.to_string())
        .map_err(|e| AppError::Invalid(format!("session_id 非法身份串：{e}")))?;
    Ok(AdkIdentity::new(app_name, user_id, session_id))
}
