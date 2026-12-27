use util::redact::Redactor;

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

#[test]
fn redacts_phone_adjacent_to_chinese() {
    let r = Redactor::new();
    let out = r.redact("联系方式13800138000");
    assert!(
        !out.contains("13800138000"),
        "中文紧邻的手机号必须被脱敏：{out}"
    );
    assert!(out.contains("联系方式"), "中文文本应保留：{out}");
}

#[test]
fn redacts_hex_body_with_0x_prefix() {
    let r = Redactor::new();
    let hex = "0123456789abcdef0123456789abcdef";
    let out = r.redact(&format!("token=0x{hex}"));
    assert!(!out.contains(hex), "0x 前缀的 hex 主体必须被脱敏：{out}");
    assert!(out.contains("0x"), "0x 前缀应保留：{out}");
}

#[test]
fn bearer_token_takes_precedence_over_phone() {
    let r = Redactor::new();
    // bearer 规则必须先于 phone 执行：token 整体脱敏，不得残留 abc/手机号形明文
    let out = r.redact("Authorization: Bearer abc13800138000");
    assert_eq!(
        out, "Authorization: B***",
        "Bearer token 应整体被 bearer 规则脱敏：{out}"
    );
}

#[test]
fn boundary_semantics_match_brief_intent() {
    let r = Redactor::new();
    // 字母紧邻手机号：前邻非数字，应脱敏（与原 (?<!\d) 意图一致）
    let out = r.redact("user_13800138000");
    assert!(
        !out.contains("13800138000"),
        "字母紧邻的手机号应被脱敏：{out}"
    );
    // g 字母紧邻 hex：g 不在 hex 字符集，应脱敏
    let hex = "0123456789abcdef0123456789abcdef";
    let out2 = r.redact(&format!("flag=g{hex}"));
    assert!(!out2.contains(hex), "g 紧邻的 hex 应被脱敏：{out2}");
    // 更长数字串内的 11 位手机号：前邻是数字，不脱敏（与原 (?<!\d) 意图一致，避免误伤）
    let out3 = r.redact("编号1138001380000尾");
    assert!(out3.contains("1138001380000"), "长数字串应保持原样：{out3}");
}
