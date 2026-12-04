use util::error::{AppError, ErrorCode, ErrorEnvelope};

#[test]
fn envelope_serializes_camel_case() {
    let env = ErrorEnvelope::from(AppError::Unauthenticated);
    let json = serde_json::to_value(&env).unwrap_or_default();
    assert_eq!(json["code"], ErrorCode::UNAUTHENTICATED);
    assert_eq!(
        json["traceId"],
        json["traceId"].as_str().unwrap_or_default()
    );
    assert!(json.get("message").is_some());
}

#[test]
fn code_segments_are_disjoint_and_ordered() {
    // 分段区间互斥校验（抽查关键边界）
    assert_eq!(ErrorCode::OK, 0);
    assert!((1000..2000).contains(&ErrorCode::INVALID_PARAM));
    assert!((2000..3000).contains(&ErrorCode::UNAUTHENTICATED));
    assert!((3000..4000).contains(&ErrorCode::PERMISSION_DENIED));
    assert!((4000..5000).contains(&ErrorCode::SESSION_CONFLICT));
    assert!((5000..6000).contains(&ErrorCode::DB_CONSTRAINT));
    assert!((6000..7000).contains(&ErrorCode::LLM_UPSTREAM));
    assert!((9000..10000).contains(&ErrorCode::INTERNAL));
}

#[test]
fn internal_error_hides_details() {
    let env = ErrorEnvelope::from(AppError::Internal("db pool crashed".into()));
    assert_eq!(env.code, ErrorCode::INTERNAL);
    assert_eq!(env.message, "内部错误"); // 不透出内部细节
}

#[test]
fn forbidden_and_notfound_share_probing_safe_message() {
    let f = ErrorEnvelope::from(AppError::Forbidden);
    let n = ErrorEnvelope::from(AppError::NotFound);
    assert_eq!(f.message, n.message); // 防探测统一文案
}
