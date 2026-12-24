//! 输出治理三段管线：压缩（仅折叠连续空行，保留缩进） → 脱敏 → 截断。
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
    let out = gov.govern("a\n\n\n\nb     c\n   \n\t\n   \nd");
    assert!(!out.contains("\n\n\n"), "连续空行（含纯空格行）被压缩");
    assert_eq!(out, "a\n\nb     c\n\nd", "空行折叠但非空行内空格逐字保留");
}

#[test]
fn compress_preserves_indentation_and_diff_fidelity() {
    // 回归锁（原 split_whitespace().join(" ") 剥光缩进致 read_file/edit diff 损毁）：
    // 缩进、多空格对齐、diff 上下文行的前导空格与空上下文行全部逐字保留。
    let gov = OutputGovernor::new(10_000, Redactor::new());
    let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,5 +1,6 @@\n fn foo() {\n-    let x = 1;\n+    let x   =  2;\n+\n+        let y = 3;\n\n\n     if true {   }\n }";
    let out = gov.govern(diff);
    assert_eq!(
        out,
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,5 +1,6 @@\n fn foo() {\n-    let x = 1;\n+    let x   =  2;\n+\n+        let y = 3;\n\n     if true {   }\n }",
        "unified diff 上下文/增删前缀与缩进零改动（仅连续空行折叠）"
    );

    let py =
        "def outer():\n    def inner():\n        return \"  spaced   out  \"\n    return inner()";
    assert_eq!(gov.govern(py), py, "Python 缩进与字符串内空格逐字保留");

    // 脱敏仍然先于截断且不破坏缩进（在 clean 之后截断）
    let small = OutputGovernor::new(40, Redactor::new());
    let src = "fn main() {\n    let key = \"sk-abcdef1234567890abcdefghijkl\";\n    println!(\"{key}\");\n}";
    let cleaned = small.clean(src);
    assert!(
        cleaned.starts_with("fn main() {\n    let key = \""),
        "{cleaned}"
    );
    assert!(!cleaned.contains("sk-abcdef1234567890"), "密钥已脱敏");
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
