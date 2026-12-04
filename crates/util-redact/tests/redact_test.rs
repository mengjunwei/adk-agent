use util_redact::Redactor;

#[test]
fn redacts_email_phone_and_tokens() {
    let r = Redactor::new();
    let out = r.redact("联系 a.b@example.com 或 13800138000，token: Bearer abcdef123456，key: sk-proj-9f8e7d6c5b4a");
    assert!(!out.contains("a.b@example.com"), "email 必须被掩码：{out}");
    assert!(!out.contains("13800138000"), "手机号必须被掩码：{out}");
    assert!(
        !out.contains("abcdef123456"),
        "Bearer token 必须被掩码：{out}"
    );
    assert!(!out.contains("9f8e7d6c5b4a"), "api key 必须被掩码：{out}");
    assert!(out.contains("a***"), "email 保留首部：{out}");
}

#[test]
fn keeps_normal_text() {
    let r = Redactor::new();
    let out = r.redact("普通的中文与 English text 12345");
    assert_eq!(out, "普通的中文与 English text 12345");
}
