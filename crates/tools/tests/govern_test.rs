//! 输出治理三段管线：压缩 → 截断 → 脱敏。
use tools::OutputGovernor;
use util_redact::Redactor;

#[test]
fn truncate_then_redact() {
    let gov = OutputGovernor::new(16, Redactor::new());
    let out = gov.govern("token=sk-abcdef1234567890 以及更多更长的输出内容超过阈值");
    assert!(
        out.chars().count() <= 16 + 15, // head 16 + "\n...[truncated]" 15 字符
        "截断到阈值附近（含截断标记）"
    );
    assert!(out.ends_with("...[truncated]"), "英文截断尾标");
    assert!(!out.contains("sk-abcdef1234567890"), "密钥被脱敏");
}

#[test]
fn short_output_untouched_but_redacted() {
    let gov = OutputGovernor::new(1000, Redactor::new());
    let out = gov.govern("正常输出 phone=13800138000");
    assert!(out.contains("正常输出"));
    assert!(!out.contains("13800138000"), "手机号脱敏");
}

#[test]
fn compress_whitespace_and_collapse_blank_lines() {
    let gov = OutputGovernor::new(1000, Redactor::new());
    let out = gov.govern("a\n\n\n\nb     c");
    assert!(!out.contains("\n\n\n"), "连续空行被压缩");
}

#[test]
fn redact_precedes_truncate_no_partial_key_leak() {
    // 回归：截断切开密钥后前半截不再命中规则会原样泄漏——脱敏必须先于截断。
    let gov = OutputGovernor::new(12, Redactor::new());
    let secret = "sk-abcdef1234567890xyzw";
    let out = gov.govern(&format!(
        "token={secret} 以及更多更长的输出内容强制触发截断"
    ));
    assert!(
        !out.contains("sk-"),
        "输出不含密钥任何前缀片段（如 sk-、sk-abcdef）"
    );
    assert!(!out.contains(secret), "完整密钥被脱敏");
}
