//! 输出治理三段管线（设计 §4.2）：① 压缩（连续空白/空行）② 脱敏 ③ 截断（阈值 + 尾标）。
use util_redact::Redactor;

pub struct OutputGovernor {
    max_chars: usize,
    redactor: Redactor,
}

impl OutputGovernor {
    pub fn new(max_chars: usize, redactor: Redactor) -> Self {
        Self {
            max_chars,
            redactor,
        }
    }

    /// 三段管线；顺序固定：压缩 → 脱敏 → 截断（脱敏必须在截断之前——截断切开密钥会使
    /// 前半截不再命中规则而原样泄漏；Redactor 占位符远短于 max_chars，反向顺序无泄漏面）。
    pub fn govern(&self, raw: &str) -> String {
        let compressed = compress(raw);
        let redacted = self.redactor.redact(&compressed);
        truncate(&redacted, self.max_chars)
    }
}

fn compress(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0usize;
    for line in raw.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
            out.push('\n');
        } else {
            blank_run = 0;
            out.push_str(&collapsed);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n...[truncated]")
}
