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

/// 会话锚表提供器（session_id → 锚表）：大结果治理面（MCP 通道）按会话取表改写。
pub type SessionAnchorTables = std::sync::Arc<dyn Fn(&str) -> Option<AnchorTable> + Send + Sync>;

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
    while cursor < line.len() {
        // 评审定点2 修：收集游标起**全部表项×全部形态**的边界合法命中，取最早
        // pos（同 pos 取最长 needle——防嵌套根歧义），消费后自新游标重扫——
        // 表序优先+前跳会让首表项命中把「游标→命中点」段内其他根 occurrence
        // 原文透传（跨根同行漏改写实证：diff 头行先 legacy 后 worktree）。
        let mut best: Option<(usize, usize, &str)> = None;
        for (root, anchor) in table {
            let root_str = strip_verbatim_prefix(root).to_string_lossy().into_owned();
            // 四形态（评审 O-B 修+UNC）：本地 verbatim / UNC verbatim（网络盘根）/
            // 反斜杠 / 正斜杠
            let forward = root_str.replace('\\', "/");
            let verbatim = format!(r"\\?\{root_str}");
            let unc_verbatim = root_str
                .strip_prefix(r"\\")
                .map(|rest| format!(r"\\?\UNC\{rest}"));
            let mut forms: Vec<&str> = Vec::with_capacity(4);
            if let Some(u) = unc_verbatim.as_ref() {
                forms.push(u.as_str());
            }
            forms.push(verbatim.as_str());
            forms.push(root_str.as_str());
            forms.push(forward.as_str());
            for needle in forms {
                let Some(rel) = find_case_fold_ascii(&line[cursor..], needle) else {
                    continue;
                };
                let pos = cursor + rel;
                let after = &line[pos + needle.len()..];
                if !is_path_boundary(after) {
                    // 前缀兄弟段（如 …s1 与 …s12）：本形态不命中
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bpos, blen, _)) => pos < bpos || (pos == bpos && needle.len() > blen),
                };
                if better {
                    best = Some((pos, needle.len(), anchor));
                }
            }
        }
        match best {
            Some((pos, len, anchor)) => {
                out.push_str(&line[cursor..pos]);
                out.push_str(anchor);
                let after = &line[pos + len..];
                let (tail, consumed) = normalize_path_tail(after);
                out.push_str(&tail);
                cursor = pos + len + consumed;
            }
            None => {
                // 游标处无任何根命中：放行一个字符（UTF-8 安全）
                let step = line[cursor..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
                out.push_str(&line[cursor..cursor + step]);
                cursor += step;
            }
        }
    }
    out
}

/// 命中边界（评审 O-A 修·召回补齐）：后随字符**不在路径续接字符集**（字母数字/
/// `.`/`_`/`-`/`~`）即命中——分隔符、引号、空格、冒号、等号、CRLF、串尾全为
/// 命中面（裸根后随空格/`:行:列`/`=值` 形态收复）；前缀兄弟保护不受损
/// （`…s12` 后随数字=续接字符→不命中）。
fn is_path_boundary(after: &str) -> bool {
    match after.chars().next() {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '.' || c == '_' || c == '-' || c == '~'),
    }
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

    /// 评审定点2 锁：跨根同行（diff 头行形态——表序首项命中前跳漏改写复现形态）
    /// 两根全改写。
    #[test]
    fn cross_root_same_line_all_rewritten() {
        let t = table(); // 表序：worktree 在前、legacy 在后（复现顺序敏感形态）
        assert_eq!(
            rewrite_host_paths(
                r"Files C:\data\workspace\a.txt and C:\data\worktrees\p1\s1\b.txt differ",
                &t
            ),
            "Files /legacy/a.txt and /workspace/b.txt differ"
        );
        // 反序同样全改写
        assert_eq!(
            rewrite_host_paths(
                r"Files C:\data\worktrees\p1\s1\b.txt and C:\data\workspace\a.txt differ",
                &t
            ),
            "Files /workspace/b.txt and /legacy/a.txt differ"
        );
    }

    /// 评审 O-A 锁：裸根后随非路径字符（空格/冒号/等号/句点外字符）形态召回。
    #[test]
    fn bare_root_followed_by_non_path_chars_recalled() {
        let t = vec![(PathBuf::from(r"C:\wt\s1"), WORKSPACE_ANCHOR.to_string())];
        assert_eq!(
            rewrite_host_paths(r"C:\wt\s1:5:3 missing", &t),
            "/workspace:5:3 missing"
        );
        assert_eq!(rewrite_host_paths(r"C:\wt\s1 done", &t), "/workspace done");
        assert_eq!(
            rewrite_host_paths(r"set X=C:\wt\s1", &t),
            "set X=/workspace"
        );
        // 召回不破兄弟保护：数字续接（s12）与点续接（s1.txt）仍不命中
        assert_eq!(rewrite_host_paths(r"C:\wt\s12\f", &t), r"C:\wt\s12\f");
        assert_eq!(rewrite_host_paths(r"C:\wt\s1.txt", &t), r"C:\wt\s1.txt");
    }

    /// 评审 O-B 锁：UNC 根（网络盘部署）普通与 verbatim 两形态。
    #[test]
    fn unc_root_forms_rewritten() {
        let t = vec![(
            PathBuf::from(r"\\nas\share\ws"),
            WORKSPACE_ANCHOR.to_string(),
        )];
        assert_eq!(
            rewrite_host_paths(r"\\nas\share\ws\f.txt", &t),
            "/workspace/f.txt"
        );
        assert_eq!(
            rewrite_host_paths(r"\\?\UNC\nas\share\ws\f.txt", &t),
            "/workspace/f.txt"
        );
    }

    /// 评审 §三 前缀兄弟八形态对抗矩阵（防误改写方向全量锁）。
    #[test]
    fn prefix_sibling_adversarial_matrix_all_passthrough() {
        let t = table();
        let hosts = [
            r"C:\data\worktrees\p1\s10\f",
            r"C:\data\worktrees\p1\s1x\f",
            "C:/data/worktrees/p1/s12/f",
            r"C:\data\workspace-backup\f",
            r"C:\data\workspaceX\f",
            r"D:\data\workspace\f",
            r"C:\data\worktreez\f",
        ];
        for host in hosts {
            assert_eq!(
                rewrite_host_paths(host, &t),
                host,
                "前缀兄弟不得误改写: {host}"
            );
        }
    }

    #[test]
    fn exact_resolve_cwd_payload_rewritten() {
        // 评审定点1 补面（resolve_cwd 错误载体）：verbatim 候选 payload + 非verbatim
        // 锚表根——verbatim needle 形态命中
        let root = PathBuf::from(
            r"C:\Users\mengj\AppData\Local\Temp\.tmp64fJ8E\worktrees\01a2c395-6ccc-7384-86e9-453d334bd5c6",
        );
        let payload: &str = "cwd 不存在或不是目录：\\\\?\\C:\\Users\\mengj\\AppData\\Local\\Temp\\.tmp64fJ8E\\worktrees\\01a2c395-6ccc-7384-86e9-453d334bd5c6\\other-sid";

        let out = rewrite_host_paths(payload, &[(root, "/workspace".to_string())]);
        assert!(out.contains("/workspace"), "改写未生效: {out:?}");
        assert!(!out.contains("AppData"), "宿主真值残留: {out:?}");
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
