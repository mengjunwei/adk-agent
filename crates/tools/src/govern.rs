//! 输出治理三段管线（设计 §4.2）：① 压缩（仅折叠连续零长度空行）② 脱敏 ③ 截断（阈值 + 尾标）。
use util::redact::Redactor;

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
        let redacted = self.clean(raw);
        self.truncate(&redacted)
    }

    /// 前两段（仅折叠连续空行 → 脱敏，不截断）：供落盘保真路径在截断前拿到完整
    /// 脱敏文本——行内截断与落盘文件同源，落盘文件首段与模型所见行内头部逐字节一致。
    pub fn clean(&self, raw: &str) -> String {
        self.redactor.redact(&compress(raw))
    }

    /// 在 `clean` 结果上做阈值截断（尾标与 [`Self::govern`] 一致）。
    pub fn truncate(&self, redacted: &str) -> String {
        truncate(redacted, self.max_chars)
    }

    /// 只做脱敏（不改空白/缩进/空行）：供落盘 JSON 等字节保真文本在写盘前调用。
    pub fn redact_only(&self, raw: &str) -> String {
        self.redactor.redact(raw)
    }

    /// 行内截断阈值（字符数）。
    pub fn max_chars(&self) -> usize {
        self.max_chars
    }
}

/// 只折叠连续**零长度**空行（`line.is_empty()`），绝不改动非空行与含空白字符行的
/// 原始字符与缩进——read_file 代码缩进、edit diff 的 `-`/`+`/上下文前缀、unified diff
/// 的单空格空上下文行 `" "`（`similar` 的 unified_diff 对空上下文行只带一个前导空格）
/// 与 shell 对齐表格均须逐字保真：`" "`/`"\t"` 这类含空白字符的行是真实内容行，
/// 折叠或剥空格会让 diff 回执 hunk 行数与 `@@` 计数漂移（评审 ③b Low-a）。
fn compress(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0usize;
    for line in raw.lines() {
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
            out.push('\n');
        } else {
            blank_run = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end_matches('\n').to_string()
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n...[truncated]")
}
