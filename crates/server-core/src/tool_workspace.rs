//! 工具产物落会话 worktree `.tool-results/{session}/` 的共用 helper（item 282
//! B-1 vision 编辑产物副本 + B-3 附件落工作区工具 save_attachment_to_workspace）。
//!
//! 落点口径（设计书 D-282-2）：`.tool-results` 是框架排除区（不进 git 回写/
//! 检查点）、跨 run 保留、位于会话 worktree 可写授权根内——沙盒 shell 与
//! read_file 均可按工作区相对路径直达。回执路径统一 `/` 分隔（宿主绝对根零出面）。
//!
//! 路径安全（B-3 新增外写入入口后的统一防线）：逐段 `symlink_metadata` 拒绝符号
//! 链接/目录联接与中间非目录段，落盘前做 canonical 包含断言（兜底重解析点类
//! 逃逸），最终写入走 `tools::atomic_write`（唯一临时文件 + rename 替换——失败
//! 不留半截文件、覆盖语义原子）。

use std::io;
use std::path::{Path, PathBuf};

/// 框架工具结果目录名（`.tool-results/{session_id}/`——与 tools::tool_results
/// 会话目录命名同口径）。
pub(crate) const TOOL_RESULTS_DIR: &str = ".tool-results";

/// B-3 `path` 入参边界：段数上限 / 单段字符上限 / 相对路径总字符上限（有界防
/// 滥用）。单段 128 与 [`sanitize_file_segment`] 截断口径一致。
pub(crate) const MAX_PATH_COMPONENTS: usize = 8;
pub(crate) const MAX_COMPONENT_CHARS: usize = 128;
pub(crate) const MAX_REL_PATH_CHARS: usize = 255;

/// 会话 id 路径片段净化（只留 ASCII 字母数字/`-`/`_`，超 64 截断——与
/// tools::tool_results 会话目录命名同口径；防路径穿越/非法字符）。
pub(crate) fn sanitize_session_part(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if s.is_empty() { "anon".into() } else { s }
}

/// 文件名段消毒（单段，保留 Unicode/中日韩）：控制字符/空白/路径分隔/Windows
/// 非法字符折叠 `_`，去首尾空白与点；Windows 保留设备名（CON/PRN/AUX/NUL/COM1-9/
/// LPT1-9，按首个 `.` 前段判定）前置 `_` 规避设备重定向；消毒后为空返回 None
/// （调用方决定回落或拒绝）。与 attachments 上传 key 的 sanitize 口径同形（不
/// 依赖该 crate 内部实现，本模块保持特征中立）。
pub(crate) fn sanitize_file_segment(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control()
                || c.is_whitespace()
                || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    let trimmed: String = trimmed.chars().take(MAX_COMPONENT_CHARS).collect();
    let stem = trimmed.split('.').next().unwrap_or(trimmed.as_str());
    if is_windows_reserved_stem(stem) {
        Some(format!("_{trimmed}"))
    } else {
        Some(trimmed)
    }
}

/// Windows 保留设备名判定（不分大小写；按 `.` 前 stem 匹配——`nul.txt` 在
/// Windows 上同样映射到设备）。清单对齐微软 Naming Files 文档：`CON`/`PRN`/
/// `AUX`/`NUL`/`COM1-9`/`LPT1-9` 之外含 `CONIN$`/`CONOUT$`/`CLOCK$` 与上标
/// 数字形态 `COM¹`/`COM²`/`COM³`、`LPT¹`/`LPT²`/`LPT³`（U+00B9/B2/B3）。
fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    matches!(
        rest,
        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{00B9}" | "\u{00B2}" | "\u{00B3}"
    )
}

/// B-3 `path` 入参规范化（`normalize_requested_path`）：仅接受
/// `.tool-results/{session_part}/` 内的相对文件名/子路径，返回消毒后的段序列。
///
/// 拒绝面（错误文案交调用方映射工具错误，均无任何写入）：绝对路径（首字符 `/`
/// 或 `\`）、盘符/流分隔符 `:`、控制字符、`. `/`..` 段、空段（连续分隔符/首尾
/// 分隔符）、超长段/过多段/过长路径、消毒后为空的段。`\` 视为分隔符归一
/// （Windows 风格相对路径友好），归一后仍走同一套段校验。
/// 宽容面：若模型带上 `.tool-results/{session_part}/` 前缀则剥除（要求与当前
/// 会话目录全等——指向其它会话目录一律拒绝）；段内空白与 `< > " | ? *` 等
/// 非法字符经 [`sanitize_file_segment`] 消毒为 `_`（落点仍在允许区内）。
pub(crate) fn normalize_requested_path(
    raw: &str,
    session_part: &str,
) -> Result<Vec<String>, String> {
    let mut trimmed = raw.trim();
    // 前导 "./"（或 ".\\"）归一剥离（模型偶发相对路径前缀；剥离后仍走同一套
    // 段校验——"./../x" → "../x" 照拒不误放）
    while let Some(rest) = trimmed
        .strip_prefix("./")
        .or_else(|| trimmed.strip_prefix(".\\"))
    {
        trimmed = rest;
    }
    if trimmed.is_empty() {
        return Err("path 为空".into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("path 含控制字符".into());
    }
    if trimmed.contains(':') {
        return Err("path 不得含 `:`（盘符/流分隔符非法）".into());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err("path 不得为绝对路径".into());
    }
    let raw_segs: Vec<&str> = trimmed.split(['/', '\\']).collect();
    for seg in &raw_segs {
        if seg.is_empty() {
            return Err("path 含空路径段（连续 `/` 或首尾 `/` 非法）".into());
        }
        if *seg == "." || *seg == ".." {
            return Err("path 不得含 `.`/`..` 段（拒绝路径穿越）".into());
        }
        if seg.chars().count() > MAX_COMPONENT_CHARS {
            return Err(format!("path 路径段过长（>{MAX_COMPONENT_CHARS} 字符）"));
        }
    }
    // 前缀剥离：仅 `.tool-results/{当前会话目录}/` 可剥（其它会话目录拒绝）
    let mut start = 0usize;
    if raw_segs.first().copied() == Some(TOOL_RESULTS_DIR) {
        if raw_segs.get(1).copied() == Some(session_part) {
            start = 2;
        } else {
            return Err(format!(
                "path 带 .tool-results 前缀时其后只能是当前会话目录 `{TOOL_RESULTS_DIR}/{session_part}/`"
            ));
        }
    }
    let rest = &raw_segs[start..];
    if rest.is_empty() {
        return Err("path 缺少文件名".into());
    }
    if rest.len() > MAX_PATH_COMPONENTS {
        return Err(format!("path 路径层级过深（>{MAX_PATH_COMPONENTS} 层）"));
    }
    let mut comps = Vec::with_capacity(rest.len());
    for seg in rest {
        let clean = sanitize_file_segment(seg)
            .ok_or_else(|| format!("path 段「{seg}」消毒后为空（非法）"))?;
        comps.push(clean);
    }
    let total = comps.iter().map(|c| c.chars().count()).sum::<usize>() + comps.len();
    if total > MAX_REL_PATH_CHARS {
        return Err(format!("path 总长过长（>{MAX_REL_PATH_CHARS} 字符）"));
    }
    Ok(comps)
}

/// 落盘失败分类（调用方决定旁路 warn 或工具错误码映射）：`UnsafePath` = 路径
/// 越界/符号链接或联接逃逸/非法段（安全拒绝，零写入）；`Io` = 建目录/写盘等
/// IO 失败（原子写保证无半截文件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteCopyError {
    /// 路径安全拒绝（零写入）。
    UnsafePath(String),
    /// 建目录/写盘 IO 失败。
    Io(String),
}

impl std::fmt::Display for WriteCopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsafePath(reason) => write!(f, "unsafe path: {reason}"),
            Self::Io(reason) => write!(f, "io: {reason}"),
        }
    }
}

/// 单段兜底校验（防调用方传入未消毒段——`/`/`\`/`:`/控制字符/`.`/`..`/空段
/// 一律安全拒绝）。
fn validate_component(comp: &str) -> Result<(), WriteCopyError> {
    let bad = comp.is_empty()
        || comp == "."
        || comp == ".."
        || comp.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        });
    if bad {
        return Err(WriteCopyError::UnsafePath(format!("非法路径段：{comp:?}")));
    }
    Ok(())
}

/// 写 `<root>/.tool-results/{sanitized-session}/{components 以 / 连接}`，返回
/// 工作区相对路径（统一 `/` 分隔）。
///
/// 实现要点：① 逐段走查（自 `root` 起：`.tool-results` → 会话目录 → 子路径各段），
/// 已存在段必须是真实目录/常规文件（符号链接、目录联接等重解析点一律拒绝）；
/// 缺失目录逐级 `create_dir`；② 落盘前对目标父目录 `canonicalize`，断言其仍在
/// 规范化 `root` 之内（兜底 Windows junction 等 `symlink_metadata` 不识别为
/// symlink 的重解析点逃逸）；③ 最终写入走 `tools::atomic_write`（同目录唯一临时
/// 文件 + rename 替换——失败/中断不留半截目标文件；已存在目标原子覆盖）。
pub(crate) fn write_tool_result_copy(
    root: &Path,
    session_key: &str,
    components: &[String],
    bytes: &[u8],
) -> Result<String, WriteCopyError> {
    if components.is_empty() {
        return Err(WriteCopyError::UnsafePath("空文件路径".into()));
    }
    for comp in components {
        validate_component(comp)?;
    }
    let session_part = sanitize_session_part(session_key);
    let mut segments: Vec<&str> = Vec::with_capacity(components.len() + 2);
    segments.push(TOOL_RESULTS_DIR);
    segments.push(&session_part);
    segments.extend(components.iter().map(String::as_str));
    let last_idx = segments.len() - 1;
    let mut cur: PathBuf = root.to_path_buf();
    for (i, seg) in segments.iter().enumerate() {
        let next = cur.join(seg);
        match std::fs::symlink_metadata(&next) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(WriteCopyError::UnsafePath(format!(
                        "路径段为符号链接（拒绝）：{seg}"
                    )));
                }
                if i < last_idx {
                    if !meta.is_dir() {
                        return Err(WriteCopyError::UnsafePath(format!(
                            "路径中间段不是目录：{seg}"
                        )));
                    }
                } else if meta.is_dir() {
                    return Err(WriteCopyError::UnsafePath(
                        "目标路径是目录，需给出文件名".into(),
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if i < last_idx {
                    match std::fs::create_dir(&next) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            // 并发创建：复核为真实目录（非符号链接）才继续
                            match std::fs::symlink_metadata(&next) {
                                Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
                                _ => {
                                    return Err(WriteCopyError::UnsafePath(format!(
                                        "路径段不是可用目录：{seg}"
                                    )));
                                }
                            }
                        }
                        Err(e) => {
                            return Err(WriteCopyError::Io(format!("创建目录失败（{seg}）：{e}")));
                        }
                    }
                }
            }
            Err(e) => {
                return Err(WriteCopyError::Io(format!("路径探测失败（{seg}）：{e}")));
            }
        }
        cur = next;
    }
    // canonical 包含断言（兜底目录联接/重解析点类逃逸）：目标父目录真值必须在根内
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| WriteCopyError::Io(format!("工作区根规范化失败：{e}")))?;
    let parent = cur
        .parent()
        .ok_or_else(|| WriteCopyError::UnsafePath("目标路径无父目录".into()))?;
    let canon_parent = std::fs::canonicalize(parent)
        .map_err(|e| WriteCopyError::Io(format!("目标目录规范化失败：{e}")))?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(WriteCopyError::UnsafePath(
            "目标路径越出工作区根（拒绝）".into(),
        ));
    }
    tools::atomic_write(&cur, bytes).map_err(|e| WriteCopyError::Io(format!("写盘失败：{e}")))?;
    let mut rel = String::from(TOOL_RESULTS_DIR);
    rel.push('/');
    rel.push_str(&session_part);
    for comp in components {
        rel.push('/');
        rel.push_str(comp);
    }
    Ok(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "adk-tool-workspace-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        dir
    }

    #[test]
    fn sanitize_session_part_keeps_safe_chars_and_caps_length() {
        assert_eq!(
            sanitize_session_part("01921b2a-aaaa-7bbb"),
            "01921b2a-aaaa-7bbb"
        );
        assert_eq!(sanitize_session_part("..\\../x"), "______x");
        assert_eq!(sanitize_session_part(""), "anon");
        assert_eq!(sanitize_session_part("abc/def").chars().count(), 7);
        let long = "a".repeat(100);
        assert_eq!(sanitize_session_part(&long).chars().count(), 64);
    }

    #[test]
    fn normalize_requested_path_rejects_traversal_and_escapes() {
        let sid = "01921b2a-aaaa-7bbb";
        for bad in [
            "../evil.txt",
            "..\\evil.txt",
            "a/../../evil.txt",
            "/etc/passwd",
            "\\windows\\system32\\x",
            "C:/evil.txt",
            "C:evil.txt",
            "a//b.txt",
            "dir/",
            ".",
            "..",
            "a/./b",
            ".tool-results/other-session/x.png",
            ".tool-results/",
            "a\u{0001}b.txt",
            "a\u{0000}b.txt",
            "...",
        ] {
            let got = normalize_requested_path(bad, sid);
            assert!(got.is_err(), "应拒绝 {bad:?}，实际 {got:?}");
        }
    }

    #[test]
    fn normalize_requested_path_accepts_relative_subpaths_and_sanitizes() {
        let sid = "01921b2a-aaaa-7bbb";
        assert_eq!(
            normalize_requested_path("photo.png", sid).unwrap_or_default(),
            vec!["photo.png".to_string()]
        );
        assert_eq!(
            normalize_requested_path("input/photo.png", sid).unwrap_or_default(),
            vec!["input".to_string(), "photo.png".to_string()]
        );
        // Windows 风格反斜杠归一为分隔符（段校验同一套）
        assert_eq!(
            normalize_requested_path("input\\photo.png", sid).unwrap_or_default(),
            vec!["input".to_string(), "photo.png".to_string()]
        );
        // 空白与非法字符消毒到允许区
        assert_eq!(
            normalize_requested_path("my photo(1).png", sid).unwrap_or_default(),
            vec!["my_photo(1).png".to_string()]
        );
        assert_eq!(
            normalize_requested_path("a<b>c?.png", sid).unwrap_or_default(),
            vec!["a_b_c_.png".to_string()]
        );
        // 带当前会话前缀可剥
        assert_eq!(
            normalize_requested_path(&format!(".tool-results/{sid}/sub/x.png"), sid)
                .unwrap_or_default(),
            vec!["sub".to_string(), "x.png".to_string()]
        );
        // 前导 "./" 归一剥离（"./../x" 剥离后仍被 .. 拒绝）
        assert_eq!(
            normalize_requested_path("./photo.png", sid).unwrap_or_default(),
            vec!["photo.png".to_string()]
        );
        assert!(normalize_requested_path("./../x.txt", sid).is_err());
        assert!(normalize_requested_path("./", sid).is_err());
    }

    #[test]
    fn sanitize_file_segment_neutralizes_windows_reserved_device_names() {
        assert_eq!(sanitize_file_segment("CON").as_deref(), Some("_CON"));
        assert_eq!(
            sanitize_file_segment("nul.txt").as_deref(),
            Some("_nul.txt")
        );
        assert_eq!(sanitize_file_segment("com1").as_deref(), Some("_com1"));
        assert_eq!(
            sanitize_file_segment("lpt9.log").as_deref(),
            Some("_lpt9.log")
        );
        // L1 补全：CONIN$/CONOUT$/CLOCK$ 与上标数字形态（微软 Naming Files 清单）
        assert_eq!(sanitize_file_segment("conin$").as_deref(), Some("_conin$"));
        assert_eq!(
            sanitize_file_segment("conin$.txt").as_deref(),
            Some("_conin$.txt")
        );
        assert_eq!(
            sanitize_file_segment("CONOUT$").as_deref(),
            Some("_CONOUT$")
        );
        assert_eq!(sanitize_file_segment("clock$").as_deref(), Some("_clock$"));
        assert_eq!(
            sanitize_file_segment("clock$.log").as_deref(),
            Some("_clock$.log")
        );
        assert_eq!(sanitize_file_segment("COM¹").as_deref(), Some("_COM¹"));
        assert_eq!(
            sanitize_file_segment("com².txt").as_deref(),
            Some("_com².txt")
        );
        assert_eq!(sanitize_file_segment("LPT³").as_deref(), Some("_LPT³"));
        assert_eq!(
            sanitize_file_segment("lpt¹.log").as_deref(),
            Some("_lpt¹.log")
        );
        // 非保留对照（不误伤普通名字）
        assert_eq!(
            sanitize_file_segment("console.txt").as_deref(),
            Some("console.txt")
        );
        assert_eq!(sanitize_file_segment("com0").as_deref(), Some("com0"));
        assert_eq!(sanitize_file_segment("com¹x").as_deref(), Some("com¹x"));
        assert_eq!(sanitize_file_segment("clock").as_deref(), Some("clock"));
        assert_eq!(sanitize_file_segment("conin").as_deref(), Some("conin"));
    }

    #[test]
    fn write_tool_result_copy_roundtrip_and_overwrite() {
        let root = temp_dir("rt");
        let sid = "01921b2a-aaaa-7bbb";
        let rel = write_tool_result_copy(&root, sid, &["sub".into(), "a.png".into()], b"one")
            .unwrap_or_else(|e| panic!("write: {e}"));
        assert_eq!(rel, format!(".tool-results/{sid}/sub/a.png"));
        assert_eq!(
            std::fs::read(root.join(&rel)).unwrap_or_default(),
            b"one".to_vec()
        );
        // 原子覆盖（同路径重复写）
        let rel2 = write_tool_result_copy(&root, sid, &["sub".into(), "a.png".into()], b"two!")
            .unwrap_or_else(|e| panic!("overwrite: {e}"));
        assert_eq!(rel2, rel);
        assert_eq!(
            std::fs::read(root.join(&rel)).unwrap_or_default(),
            b"two!".to_vec()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_tool_result_copy_rejects_intermediate_file_and_symlink_escape() {
        let root = temp_dir("sym");
        let sid = "01921b2a-aaaa-7bbb";
        let base = root.join(TOOL_RESULTS_DIR).join(sid);
        std::fs::create_dir_all(&base).unwrap_or_else(|e| panic!("mkdir: {e}"));
        // 中间段是普通文件 → 拒绝
        std::fs::write(base.join("blocker"), b"x").unwrap_or_else(|e| panic!("占位: {e}"));
        let got = write_tool_result_copy(&root, sid, &["blocker".into(), "x.txt".into()], b"data");
        assert!(
            matches!(got, Err(WriteCopyError::UnsafePath(_))),
            "中间段为文件应拒绝: {got:?}"
        );
        // 符号链接逃逸（平台允许建链才验；Windows 未开开发者模式时 symlink_dir
        // 无权限，改由 unix/Windows junction 腿覆盖）
        let outside = temp_dir("outside");
        let link = base.join("escape");
        let made = make_dir_link(&link, &outside);
        if made {
            let got =
                write_tool_result_copy(&root, sid, &["escape".into(), "x.txt".into()], b"data");
            assert!(
                matches!(got, Err(WriteCopyError::UnsafePath(_))),
                "符号链接/目录联接逃逸应拒绝: {got:?}"
            );
            assert!(
                !outside.join("x.txt").exists(),
                "逃逸目标不得落盘: {}",
                outside.join("x.txt").display()
            );
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// 建目录链接：Unix symlink / Windows 先试 symlink_dir（需开发者模式），失败
    /// 回落 `mklink /J` 目录联接（无需管理员权限——junction 在 Windows 上不是
    /// symlink 标签，走 canonical 包含断言兜底腿）。
    fn make_dir_link(link: &Path, target: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|o| o.status.success())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (link, target);
            false
        }
    }
}
