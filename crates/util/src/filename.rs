//! 文件名/路径段消毒单源（item 282 B-3 评审 O2）：工具落工作区 `path` 段消毒
//! （server-core `tool_workspace`）与附件上传对象 key 末段消毒（attachments
//! `ArtifactService::sanitize_filename`）共用本实现——消除两处同形副本，规避
//! 保留设备名清单等规则只在一侧演进的漂移风险（B-3 评审 L1/O2）。

/// 单段字符上限（工具 `path` 段校验与消毒截断同口径）。
pub const MAX_SEGMENT_CHARS: usize = 128;

/// 文件名/路径段消毒（单段，保留 Unicode/中日韩）：控制字符/空白/路径分隔/
/// Windows 非法字符（`/ \ : * ? " < > |`）折叠 `_`，去首尾空白与点；截断至
/// [`MAX_SEGMENT_CHARS`] 字符；Windows 保留设备名（`CON`/`PRN`/`AUX`/`NUL`/
/// `COM1-9`/`LPT1-9` 及 `CONIN$`/`CONOUT$`/`CLOCK$`、`COM¹-³`/`LPT¹-³` 上标
/// 形态，按首个 `.` 前 stem 判定）前置 `_` 规避设备重定向。消毒后为空返回
/// `None`（调用方决定回落默认名或拒绝）。
pub fn sanitize_file_segment(raw: &str) -> Option<String> {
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
    let trimmed: String = trimmed.chars().take(MAX_SEGMENT_CHARS).collect();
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
pub fn is_windows_reserved_stem(stem: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutralizes_windows_reserved_device_names() {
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
    fn folds_illegal_chars_trims_dots_and_caps_length() {
        assert_eq!(
            sanitize_file_segment("my report(1).png").as_deref(),
            Some("my_report(1).png")
        );
        assert_eq!(
            sanitize_file_segment("a<b>c?.png").as_deref(),
            Some("a_b_c_.png")
        );
        assert_eq!(
            sanitize_file_segment("截图 one.png").as_deref(),
            Some("截图_one.png")
        );
        // 去首尾点；消毒后为空返回 None（空白字符先折叠为 `_`，与既有两处口径一致）
        assert_eq!(sanitize_file_segment("...").as_deref(), None);
        assert_eq!(sanitize_file_segment("").as_deref(), None);
        assert_eq!(sanitize_file_segment(" ..x.. ").as_deref(), Some("_..x.._"));
        // 截断至 MAX_SEGMENT_CHARS
        let long = "a".repeat(MAX_SEGMENT_CHARS + 20);
        let got = sanitize_file_segment(&long).unwrap_or_default();
        assert_eq!(got.chars().count(), MAX_SEGMENT_CHARS);
        // 截断后 stem 仍命中保留设备名 → 仍前置 `_`
        let con_dot = format!("con.{}", "x".repeat(200));
        let got = sanitize_file_segment(&con_dot).unwrap_or_default();
        assert_eq!(got.chars().count(), MAX_SEGMENT_CHARS + 1);
        assert!(got.starts_with("_con."), "截断后仍应规避设备名: {got}");
    }
}
