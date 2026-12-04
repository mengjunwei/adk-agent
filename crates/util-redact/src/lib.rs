//! 日志与工具输出的敏感信息掩码（工具输出治理第三段复用）。
use regex::Regex;
use std::sync::OnceLock;

/// 无状态脱敏器：规则集存于全局 OnceLock，实例本身不持有数据。
pub struct Redactor;

/// 一条脱敏规则：正则 + 可选的相邻字符边界约束。
///
/// rust regex 不支持 look-around，故用 find_iter + 手工边界检查等价实现：
/// `forbid_adjacent` 返回 true 表示该相邻字符使匹配无效（保留原文），
/// 语义与简报的 (?<!...) / (?!...) 否定环视严格一致。
struct Rule {
    re: Regex,
    forbid_adjacent: Option<fn(char) -> bool>,
}

/// phone 规则边界：前后不得是数字。
fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

/// hexkey 规则边界：前后不得是 hex 字符（`0x` 的 x 不在 hex 集，故 0x 前缀可匹配主体）。
fn is_hex_char(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// 保留首 `keep_head`、末 `keep_tail` 个字符，其余以 *** 掩码；
/// 匹配长度不足时退化为至少 3 个 *。
fn mask_match(m: &str, keep_head: usize, keep_tail: usize) -> String {
    let chars: Vec<char> = m.chars().collect();
    if chars.len() <= keep_head + keep_tail {
        return "*".repeat(chars.len().max(3));
    }
    let head: String = chars[..keep_head].iter().collect();
    let tail: String = chars[chars.len() - keep_tail..].iter().collect();
    format!("{head}***{tail}")
}

impl Rule {
    fn apply(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut last = 0;
        for m in self.re.find_iter(input) {
            // 手工边界检查：等价否定环视，命中禁止字符则跳过（保留原文）
            let invalid = self.forbid_adjacent.is_some_and(|forbid| {
                input[..m.start()].chars().next_back().is_some_and(forbid)
                    || input[m.end()..].chars().next().is_some_and(forbid)
            });
            if invalid {
                continue;
            }
            out.push_str(&input[last..m.start()]);
            // 保留首 1 字符（测试断言要求 email 掩码含 "a***"），其余全部掩码
            out.push_str(&mask_match(m.as_str(), 1, 0));
            last = m.end();
        }
        out.push_str(&input[last..]);
        out
    }
}

fn rules() -> Vec<Rule> {
    // 静态模式的 regex 编译在运行期不会失败；失败视为程序缺陷立即崩溃。
    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap_or_else(|e| panic!("内置 regex 编译失败: {pattern}: {e}"))
    }
    vec![
        Rule {
            re: re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
            forbid_adjacent: None,
        },
        // bearer/apikey 必须先于 phone：避免 token 内数字串被 phone 抢先掩码导致 token 前缀残留明文
        Rule {
            re: re(r"(?i)bearer\s+[A-Za-z0-9._\-]{8,}"),
            forbid_adjacent: None,
        },
        Rule {
            re: re(r"sk-[A-Za-z0-9\-_]{8,}"),
            forbid_adjacent: None,
        },
        Rule {
            re: re(r"1[3-9]\d{9}"),
            forbid_adjacent: Some(is_digit),
        },
        Rule {
            re: re(r"[0-9a-fA-F]{32,}"),
            forbid_adjacent: Some(is_hex_char),
        },
    ]
}

static RULES: OnceLock<Vec<Rule>> = OnceLock::new();

impl Redactor {
    pub fn new() -> Self {
        Self
    }

    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_string();
        for rule in RULES.get_or_init(rules) {
            out = rule.apply(&out);
        }
        out
    }
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}
