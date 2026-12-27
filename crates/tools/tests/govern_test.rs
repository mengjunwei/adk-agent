//! 输出治理三段管线：压缩（仅折叠连续空行，保留缩进） → 脱敏 → 截断。
use tools::OutputGovernor;
use util::redact::Redactor;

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
fn compress_only_collapses_zero_length_blank_lines() {
    let gov = OutputGovernor::new(1000, Redactor::new());
    // 零长度空行连续 → 折叠为 1；含空白字符的行（"   "、"\t"）是真实内容行，逐字保留
    let out = gov.govern("a\n\n\n\nb     c\n   \n\t\n   \nd");
    assert!(!out.contains("\n\n\n"), "连续零长度空行被折叠");
    assert_eq!(
        out, "a\n\nb     c\n   \n\t\n   \nd",
        "零长度空行折叠但含空白字符的行（空格/制表）逐字保留"
    );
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

#[test]
fn compress_preserves_diff_single_space_empty_context_lines() {
    // 评审 ③b Low-a：unified diff 的空上下文行是单空格 " "，必须逐字保留且不与相邻
    // 零长度空行合并——否则回执 hunk 行数与 `@@ -a,b +c,d @@` 计数漂移。
    let gov = OutputGovernor::new(10_000, Redactor::new());
    let diff = "--- a/x.rs\n+++ b/x.rs\n@@ -1,5 +1,5 @@\n fn f() {\n \n-    let a = 1;\n+    let a = 2;\n \n\n     let b = 3;\n }";
    let out = gov.govern(diff);
    assert_eq!(
        out, diff,
        "单空格空上下文行与缩进零改动；仅末段两个连续零长度空行折一（此处无连续空行故全等）"
    );
    assert!(
        out.contains("\n \n-    let a = 1;") && out.contains("\n+    let a = 2;\n \n"),
        "空上下文行前导空格不丢、不与相邻空行合并: {out:?}"
    );

    // 混合场景：连续零长度空行仍折叠，单空格行原样保留（hunk 内容行数可数清）
    let mixed = "--- a/y.rs\n+++ b/y.rs\n@@ -1,4 +1,4 @@\n ctx\n \n\n\n keep\n ";
    let got = gov.govern(mixed);
    assert_eq!(
        got, "--- a/y.rs\n+++ b/y.rs\n@@ -1,4 +1,4 @@\n ctx\n \n\n keep\n ",
        "三个零长度空行折叠为一个；单空格行两侧逐字保留"
    );
}
