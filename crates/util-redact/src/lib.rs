//! 日志与工具输出的敏感信息掩码（工具输出治理第三段复用）。
use regex::Regex;
use std::sync::OnceLock;

/// 无状态脱敏器：规则集存于全局 OnceLock，实例本身不持有数据。
pub struct Redactor;

fn mask(keep_head: usize, keep_tail: usize) -> impl Fn(&regex::Captures) -> String {
    move |c: &regex::Captures| {
        let m = c.get(0).map(|g| g.as_str()).unwrap_or_default();
        let chars: Vec<char> = m.chars().collect();
        if chars.len() <= keep_head + keep_tail {
            return "*".repeat(chars.len().max(3));
        }
        let head: String = chars[..keep_head].iter().collect();
        let tail: String = chars[chars.len() - keep_tail..].iter().collect();
        format!("{head}***{tail}")
    }
}

fn rules() -> Vec<(&'static str, Regex)> {
    // 静态模式的 regex 编译在运行期不会失败；失败视为程序缺陷立即崩溃。
    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap_or_else(|e| panic!("内置 regex 编译失败: {pattern}: {e}"))
    }
    vec![
        (
            "email",
            re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
        ),
        // rust regex 不支持 look-around，用 \b 边界等价（数字/hex 均为 word 字符）
        ("phone", re(r"\b1[3-9]\d{9}\b")),
        ("bearer", re(r"(?i)bearer\s+[A-Za-z0-9._\-]{8,}")),
        ("apikey", re(r"sk-[A-Za-z0-9\-_]{8,}")),
        ("hexkey", re(r"\b[0-9a-fA-F]{32,}\b")),
    ]
}

static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();

impl Redactor {
    pub fn new() -> Self {
        Self
    }

    pub fn redact(&self, input: &str) -> String {
        let all = RULES.get_or_init(rules);
        let mut out = input.to_string();
        for (_, re) in all {
            // 保留首 1 字符（测试断言要求 email 掩码含 "a***"），其余全部掩码
            out = re.replace(&out, mask(1, 0)).into_owned();
        }
        out
    }
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}
