//! 路径虚拟化锚与出口改写器（item229 P2·路径虚拟化；item178 C1/C3/C3b/C4/C6 逐通道消）。
//!
//! 模型/前端可见世界恒为虚拟锚：会话 worktree = [`WORKSPACE_ANCHOR`]、legacy 全局根 =
//! [`LEGACY_ANCHOR`]。宿主真实路径（含 `\\?\` verbatim、反斜杠、正斜杠三形态）在
//! 工具出口统一改写为锚形态——单一实现 [`rewrite_host_paths`]，会话感知出口
//! （shell 输出/错误、回执构造）共用，回放 transcript meta 因此只落锚形态（C6）。
//!
//! 入口侧镜像：shell `cwd` 参数接受锚别名（`/workspace[/...]` → 会话 worktree
//! 真根，`resolve_in_roots` 内实现——confined/unconfined/gate 三面同一校验链）。

/// 会话 worktree 的虚拟锚（提示词 environment 层、shell cwd 别名、出口改写统一形态）。
pub const WORKSPACE_ANCHOR: &str = "/workspace";
/// legacy 全局根的虚拟锚（出口改写形态；`{data}/workspace` 原地只读兜底）。
pub const LEGACY_ANCHOR: &str = "/legacy";

/// 出口改写锚表：`(宿主根, 锚)` 对——会话 worktree 与 legacy 根两元（设计 §五.3③）。
pub type AnchorTable = Vec<(std::path::PathBuf, String)>;

/// 剥离 canonicalize 产生的 `\?\` 前缀（verbatim 形态）——锚表宿主根必须为
/// 常规形态：confined 子进程回显的是 normalized 路径（无前缀），带前缀的
/// needle 永不失配（cmd.exe 会归一化输出）。
pub fn strip_verbatim_prefix(p: &std::path::Path) -> std::path::PathBuf {
    let text = p.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

/// 把 `text` 里所有宿主根路径形态（verbatim `\\?\`、反斜杠、正斜杠）改写为锚形态。
/// 逐行处理（路径不跨行）；行内多命中逐个消费；边界安全（命中后仅随分隔符/引号/
/// 串尾才替换——防 `…{sid}` 误吞 `…{sid}2`）；命中后的路径余段分隔符归一为 `/`
/// （限路径字符集内，至非路径字符/行尾止——prose 不受累）。
pub fn rewrite_host_paths(text: &str, table: &[(std::path::PathBuf, String)]) -> String {
    if table.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find('\n') {
        out.push_str(&rewrite_line(&rest[..idx], table));
        out.push('\n');
        rest = &rest[idx + 1..];
    }
    out.push_str(&rewrite_line(rest, table));
    out
}

fn rewrite_line(line: &str, table: &[(std::path::PathBuf, String)]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;
    'scan: while cursor < line.len() {
        for (root, anchor) in table {
            let root_str = root.to_string_lossy();
            // 三形态按长度降序（verbatim 最长先试）
            let forward = root_str.replace('\\', "/");
            let verbatim = format!(r"\\?\{root_str}");
            let forms: [&str; 3] = [verbatim.as_str(), root_str.as_ref(), forward.as_str()];
            for needle in forms {
                let Some(rel) = find_case_fold_ascii(&line[cursor..], needle) else {
                    continue;
                };
                let pos = cursor + rel;
                let after = &line[pos + needle.len()..];
                if !is_path_boundary(after) {
                    // 前缀兄弟段（如 …s1 与 …s12）：本形态不命中，试下一形态/根
                    continue;
                }
                out.push_str(&line[cursor..pos]);
                out.push_str(anchor);
                let (tail, consumed) = normalize_path_tail(after);
                out.push_str(&tail);
                cursor = pos + needle.len() + consumed;
                continue 'scan;
            }
        }
        // 游标处无根命中：放行一个字符（UTF-8 安全）
        let step = line[cursor..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        out.push_str(&line[cursor..cursor + step]);
        cursor += step;
    }
    out
}

/// 命中边界：后随分隔符/引号/换行（CRLF——shell 输出行尾）/串尾（防前缀兄弟误吞）。
fn is_path_boundary(after: &str) -> bool {
    after.is_empty()
        || after.starts_with('\\')
        || after.starts_with('/')
        || after.starts_with('"')
        || after.starts_with('\'')
        || after.starts_with('\r')
        || after.starts_with('\n')
}

/// 路径余段归一：`\`→`/`（其余字符原样），限路径字符集（字母数字/分隔符/`.`/`_`/
/// `-`/`~`）——至首个非路径字符或行尾止（prose/引号/`:行号` 不受累）。
/// 返回 (归一段, 消耗字节数)。
fn normalize_path_tail(after: &str) -> (String, usize) {
    let mut out = String::new();
    let mut consumed = 0usize;
    for c in after.chars() {
        let is_path_char = c == '/'
            || c == '\\'
            || c == '.'
            || c == '_'
            || c == '-'
            || c == '~'
            || c.is_alphanumeric();
        if !is_path_char {
            break;
        }
        if c == '\\' {
            out.push('/');
        } else {
            out.push(c);
        }
        consumed += c.len_utf8();
    }
    (out, consumed)
}

/// 大小写不敏感的子串查找（盘符/用户名大小写在宿主回显里可能漂移；ASCII 折叠）。
fn find_case_fold_ascii(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let hay = haystack.as_bytes();
    let nee = needle.as_bytes();
    for i in 0..=hay.len() - nee.len() {
        if hay[i..i + nee.len()]
            .iter()
            .zip(nee.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            // needle 全 ASCII（路径形态），命中点必在 UTF-8 字符边界
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn table() -> AnchorTable {
        vec![
            (
                PathBuf::from(r"C:\data\worktrees\p1\s1"),
                WORKSPACE_ANCHOR.to_string(),
            ),
            (
                PathBuf::from(r"C:\data\workspace"),
                LEGACY_ANCHOR.to_string(),
            ),
        ]
    }

    #[test]
    fn rewrites_backslash_forward_and_verbatim_forms() {
        let t = table();
        assert_eq!(
            rewrite_host_paths(r"C:\data\worktrees\p1\s1\src\main.rs", &t),
            "/workspace/src/main.rs"
        );
        assert_eq!(
            rewrite_host_paths("C:/data/worktrees/p1/s1/src/main.rs", &t),
            "/workspace/src/main.rs"
        );
        assert_eq!(
            rewrite_host_paths(r"\\?\C:\data\worktrees\p1\s1\out.txt", &t),
            "/workspace/out.txt"
        );
        assert_eq!(
            rewrite_host_paths(r"C:\data\workspace\.tool-results\a.json", &t),
            "/legacy/.tool-results/a.json"
        );
    }

    #[test]
    fn handles_multiple_occurrences_and_lines() {
        let t = table();
        assert_eq!(
            rewrite_host_paths(
                r"C:\data\worktrees\p1\s1\a.txt vs C:/data/worktrees/p1/s1/b.txt",
                &t
            ),
            "/workspace/a.txt vs /workspace/b.txt"
        );
        assert_eq!(
            rewrite_host_paths(
                "C:\\data\\worktrees\\p1\\s1\\a.txt\nC:\\data\\workspace\\b.json",
                &t
            ),
            "/workspace/a.txt\n/legacy/b.json"
        );
    }

    #[test]
    fn boundary_guards_against_prefix_siblings() {
        let t = vec![(PathBuf::from(r"C:\wt\s1"), WORKSPACE_ANCHOR.to_string())];
        // 前缀兄弟目录不得误吞（s12 ≠ s1）
        assert_eq!(
            rewrite_host_paths(r"C:\wt\s12\keep.txt", &t),
            r"C:\wt\s12\keep.txt"
        );
        // 引号边界（错误文本里带引号路径）
        assert_eq!(
            rewrite_host_paths(r#"cd "C:\wt\s1\sub" failed"#, &t),
            r#"cd "/workspace/sub" failed"#
        );
    }

    #[test]
    fn case_insensitive_drive_and_user_segments() {
        let t = vec![(PathBuf::from(r"C:\wt\s1"), WORKSPACE_ANCHOR.to_string())];
        assert_eq!(
            rewrite_host_paths(r"c:\WT\S1\f.txt", &t),
            "/workspace/f.txt"
        );
    }

    #[test]
    fn no_match_is_passthrough() {
        assert_eq!(
            rewrite_host_paths("plain text 无路径", &table()),
            "plain text 无路径"
        );
        assert_eq!(
            rewrite_host_paths("D:\\other\\path.txt", &table()),
            "D:\\other\\path.txt"
        );
    }

    #[test]
    fn prose_after_path_not_converted() {
        let t = vec![(PathBuf::from(r"C:\wt\s1"), WORKSPACE_ANCHOR.to_string())];
        // 命中后的 prose（空格截断路径余段归一）不受累
        assert_eq!(
            rewrite_host_paths(r"C:\wt\s1\f.txt and C:\other\stay.txt", &t),
            "/workspace/f.txt and C:\\other\\stay.txt"
        );
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn exact_real_strings_from_d1_scene() {
        let root = PathBuf::from(
            r"C:\Users\mengj\AppData\Local\Temp\.tmpCHdYBr\worktrees\01a2c35c-2a17-76a0-9811-cb4682777136\01a2c35c-2a19-75d3-b5a2-29e107e48b18",
        );
        let text = format!(
            "{}\r\n",
            r"C:\Users\mengj\AppData\Local\Temp\.tmpCHdYBr\worktrees\01a2c35c-2a17-76a0-9811-cb4682777136\01a2c35c-2a19-75d3-b5a2-29e107e48b18"
        );
        let out = rewrite_host_paths(&text, &[(root, "/workspace".to_string())]);
        assert!(out.contains("/workspace"), "改写未生效: {out:?}");
    }
}
