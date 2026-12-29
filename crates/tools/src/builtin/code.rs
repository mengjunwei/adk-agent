//! code 五件套（设计 §4.2 builtin-tools）：read/write/edit/glob/grep。
//! 输出全部经 OutputGovernor 三段治理（shell 同理，见 shell.rs）；
//! write/edit 持同文件写锁并回显 unified diff。
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use adk_core::{Tool, ToolContext, ToolEffect};
use adk_tool::FunctionTool;
use serde_json::{Value, json};
use similar::TextDiff;

use crate::OutputGovernor;
use crate::builtin::locks::FileLocks;

/// glob 模式分隔符归一化：Windows 路径的反斜杠在 glob 模式中是字面量，统一转 `/`。
fn glob_pattern(root: &Path, sub: &str) -> String {
    format!(
        "{}/{}",
        root.to_string_lossy().replace('\\', "/"),
        sub.replace('\\', "/")
    )
}

/// 遍历条目 → 工作区相对路径（glob 相对 root 复现测试锁定）：root 词法形态
/// strip_prefix 优先，canonical 形态兜底——glob crate 返回的路径可能剥离 `./`
/// 前缀（Windows 下 root components 开头带 CurDir 而遍历路径不带，词法逐组件
/// 比对失配），失配时全部命中被静默丢弃（真机 glob_count=2 stripped=0 实证，
/// 模型误判「工作区是空的」）。
fn relativize(root: &Path, entry: &Path, canon_root: Option<&Path>) -> Option<std::path::PathBuf> {
    if let Ok(rel) = entry.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    let cr = canon_root?;
    // 相对 entry × 绝对 canon_root 失配形态（glob 相对 root 复现第二形态）：
    // entry 已存在的权威对齐——canonicalize 后再剥前缀
    if let Ok(abs) = entry.canonicalize()
        && let Ok(rel) = abs.strip_prefix(cr)
    {
        return Some(rel.to_path_buf());
    }
    entry.strip_prefix(cr).ok().map(Path::to_path_buf)
}

/// root 外路径一律拒绝（防目录穿越）。
///
/// 两层防御：
/// 1. 绝对 rel 直接拒绝——`Path::join` 遇盘符/UNC/根组件会整体替换 root
///    （Windows 盘符 `C:\x`、drive-relative `C:x`、UNC `\\srv\share`、Unix `/x`）；
/// 2. 先按规范路径校验（文件已存在时的权威判定）；文件尚不存在（write 新建）时
///    回退为词法校验：`..` 组件逃出 root 即拒绝，且 joined 必须仍以 root 为前缀。
fn resolve(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    let absolute = rel_path.is_absolute()
        || matches!(
            rel_path.components().next(),
            Some(Component::Prefix(_) | Component::RootDir)
        );
    if absolute {
        return Err("Path escapes the workspace: absolute paths are rejected".into());
    }
    let joined = root.join(rel);
    let canon_root = root.canonicalize().map_err(|e| e.to_string())?;
    match joined.canonicalize() {
        Ok(canon) => {
            if !canon.starts_with(&canon_root) {
                return Err(
                    "Path escapes the workspace: must stay inside the working directory".into(),
                );
            }
            Ok(canon)
        }
        Err(_) => {
            // 不存在的路径：词法校验（供 write_file 新建文件）
            if lexical_escapes(&canon_root, &joined) || !joined.starts_with(root) {
                return Err(
                    "Path escapes the workspace: must stay inside the working directory".into(),
                );
            }
            Ok(joined)
        }
    }
}

/// 词法判定 `joined` 是否逃出 `root`（`..` 组件弹出 root 前缀即越界）。
fn lexical_escapes(root: &Path, joined: &Path) -> bool {
    let root_len = root.components().count();
    for (i, comp) in joined.components().enumerate() {
        if i < root_len {
            continue; // root 前缀段
        }
        if matches!(comp, Component::ParentDir) {
            return true;
        }
    }
    false
}

/// entry 是否位于 root 内：能 canonicalize 则按规范路径比较（权威判定），
/// 失败按词法组件归一（`..` 弹出深度、root 后深度为负即越界；绝对 entry 一律越界）。
/// glob 模式含 `..` 组件时走真实目录遍历把遍历引到 root 外，
/// `strip_prefix` 兜不住（`..` 作为字面组件仍匹配 root 前缀），故循环内逐 entry 前置校验。
/// `canon_root` 由调用方在循环外预算（避免逐 entry 重复系统调用）。
fn within_root(root: &Path, entry: &Path, canon_root: Option<&Path>) -> bool {
    if let (Some(cr), Ok(ce)) = (canon_root, entry.canonicalize()) {
        return ce.starts_with(cr);
    }
    let root_len = root.components().count();
    let mut depth: isize = 0;
    for comp in entry.components().skip(root_len) {
        match comp {
            Component::Prefix(_) | Component::RootDir => return false,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
        }
    }
    true
}

/// unified diff（`-`/`+` 前缀行，供 edit/write 回显）。
pub fn unified_diff(before: &str, after: &str) -> String {
    let diff = TextDiff::from_lines(before, after);
    diff.unified_diff().context_radius(2).to_string()
}

// ---------------------------------------------------------------------------
// 工具参数 schema（真机 write_file tool.internal 根治）：
// FunctionTool::new 的 parameters_schema 默认 None——模型侧工具声明没有
// parameters 字段，模型无从得知参数名，实测（真机 GLM/cc-switch）会发起
// 空参数调用（DB meta args={}）。write_file 空 path 时 resolve("") 得到
// 工作区根本身，fs::write(目录) 落 os error 5 → tool.internal（message 被脱敏，
// 模型只见 code 无法纠正）。with_parameters_schema 双效：① 声明下发参数定义，
// ② ArgumentCheck 执行前严格校验（required 缺失/未声明键 → tool.invalid_arguments
// 带 violations 明细回给模型纠正），框架 #[tool] 宏生成工具的同款语义。
// ---------------------------------------------------------------------------

/// read_file 参数（start/end_line 缺省 = 全文）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct ReadFileArgs {
    /// Workspace-relative path of the file to read.
    pub path: String,
    /// 1-based first line to read (default: from the first line).
    #[serde(default)]
    pub start_line: Option<u64>,
    /// 1-based last line to read, inclusive (default: to the last line).
    #[serde(default)]
    pub end_line: Option<u64>,
}

/// write_file 参数（path/content 均必填——空 path 是写根目录炸弹的引信）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct WriteFileArgs {
    /// Workspace-relative path of the file to write (created or overwritten).
    pub path: String,
    /// Full text content to write to the file.
    pub content: String,
}

/// edit_file 参数（old 必须恰命中一次）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct EditFileArgs {
    /// Workspace-relative path of the file to edit.
    pub path: String,
    /// Exact target string to replace (must match exactly once).
    pub old: String,
    /// Replacement string.
    pub new: String,
}

/// glob_files 参数（limit 缺省 200）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct GlobFilesArgs {
    /// Glob pattern relative to the workspace (e.g. "src/**/*.rs").
    pub pattern: String,
    /// Maximum number of matches to return (default: 200).
    #[serde(default)]
    pub limit: Option<u64>,
}

/// grep_files 参数（glob 缺省 "**/*"、limit 缺省 100）。
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct GrepFilesArgs {
    /// Regular expression to search for.
    pub pattern: String,
    /// Glob pattern limiting which files are searched (default: "**/*").
    #[serde(default)]
    pub glob: Option<String>,
    /// Maximum number of matches to return (default: 100).
    #[serde(default)]
    pub limit: Option<u64>,
}

/// 每调用根解析（item229 P1 worktree 基座·五注入点之一）：resolver 命中会话 →
/// 会话 worktree 真根；未装配/未解析回落固定根（legacy 全局根）。resolve 的相对
/// 解析与绝对拒绝语义零变化——只换根，不换规则。
fn effective_root(
    fixed: &Path,
    resolver: Option<&Arc<dyn crate::SessionRootResolver>>,
    session_id: &str,
) -> PathBuf {
    resolver
        .and_then(|r| r.root_for(session_id))
        .unwrap_or_else(|| fixed.to_path_buf())
}

pub fn code_tools(
    root: PathBuf,
    locks: Arc<FileLocks>,
    governor: Arc<OutputGovernor>,
    root_resolver: Option<Arc<dyn crate::SessionRootResolver>>,
) -> Vec<Arc<dyn Tool>> {
    let mut out: Vec<Arc<dyn Tool>> = Vec::new();

    // read_file
    {
        let root = root.clone();
        let resolver = root_resolver.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new(
                // 描述对标 CC Read（docs/prompts-comparison-2026-12-12.md G10）：
                // 相对路径约束 / 行范围闭区间 / 64K 输出预算——全部对真行为校准
                "read_file",
                "Read a file inside the workspace. Paths are workspace-relative \
(absolute paths are rejected). Reads the whole file by default; pass start_line/end_line \
(1-based, inclusive) for a range when the file is large. Output is capped at ~64,000 \
characters and then truncated — narrow the range instead of re-reading blindly.",
                move |ctx: Arc<dyn ToolContext>, args: Value| {
                    let root = root.clone();
                    let resolver = resolver.clone();
                    let gov = gov.clone();
                    async move {
                        let root = effective_root(&root, resolver.as_ref(), ctx.session_id());
                        let rel = args
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let path = resolve(&root, rel).map_err(crate::builtin::err::input_err)?;
                        let text = std::fs::read_to_string(&path)
                            .map_err(|e| crate::builtin::err::input_err(e.to_string()))?;
                        let start =
                            args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                        let end = args
                            .get("end_line")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(u64::MAX) as usize;
                        let body: String = text
                            .lines()
                            .enumerate()
                            .map(|(n, l)| (n + 1, l))
                            .filter(|(n, _)| *n >= start && *n <= end)
                            .map(|(_, l)| l.to_string())
                            .collect::<Vec<_>>()
                            .join("\n");
                        Ok(json!({ "content": gov.govern(&body) }))
                    }
                },
            )
            .with_read_only(true)
            .with_concurrency_safe(true)
            .with_effect(ToolEffect::ReadOnly)
            .with_parameters_schema::<ReadFileArgs>(),
        ));
    }

    // write_file
    {
        let root = root.clone();
        let resolver = root_resolver.clone();
        let locks = locks.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new(
                // 对标 CC Write：覆盖语义 / 父目录自动创建（真行为）/ 优先 edit_file
                "write_file",
                // 跨工具路由住描述面（Claude Code Write 工具同款口径）：改既有文件
                // 走 edit_file，整文件覆写只在确有需要时
                "Write a file inside the workspace: creates it (with parent \
directories) or overwrites it completely, then echoes a unified diff. Prefer edit_file \
for modifying existing files — it only sends the changed text; use this for new files \
or full rewrites only when the request requires it.",
                move |ctx: Arc<dyn ToolContext>, args: Value| {
                    let root = root.clone();
                    let resolver = resolver.clone();
                    let locks = locks.clone();
                    let gov = gov.clone();
                    async move {
                        let root = effective_root(&root, resolver.as_ref(), ctx.session_id());
                        let rel = args
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        // 空 path 防御（双保险，schema required 之外的闭包内兜底）：
                        // resolve("") 会返回工作区根本身，fs::write(目录) 落系统级
                        // os error（Windows error 5）——与真机 tool.internal 现场同源
                        if rel.is_empty() {
                            return Err(crate::builtin::err::input_err(
                                "'path' is required: supply a workspace-relative file path",
                            ));
                        }
                        let content = args
                            .get("content")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let path = resolve(&root, rel).map_err(crate::builtin::err::input_err)?;
                        let _guard = locks.lock(&path).await;
                        let before = std::fs::read_to_string(&path).unwrap_or_default();
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).map_err(|e| {
                                tracing::warn!(parent = %parent.display(), io = %e, "write_file mkdir 失败");
                                crate::builtin::err::internal_err(e.to_string())
                            })?;
                        }
                        // 原子落盘（同目录唯一临时文件 + rename 原子替换）：写一半进程
                        // 崩溃/kill 不留下截断半写文件；全程持有同文件写锁 _guard
                        crate::atomic_write(&path, content.as_bytes()).map_err(|e| {
                            tracing::warn!(path = %path.display(), io = %e, "write_file 原子写入失败");
                            crate::builtin::err::internal_err(e.to_string())
                        })?;
                        let diff = unified_diff(&before, content);
                        // path（后端联动批 4）：工作区相对路径随响应回显——产物桥
                        // 据此定位文件抄送对象存储；前端工具卡同享语义标题锚
                        Ok(json!({
                            "diff": gov.govern(&diff),
                            "bytes": content.len(),
                            "path": rel,
                        }))
                    }
                },
            )
            .with_effect(ToolEffect::NonIdempotent)
            .with_parameters_schema::<WriteFileArgs>(),
        ));
    }

    // edit_file
    {
        let root = root.clone();
        let resolver = root_resolver.clone();
        let locks = locks.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new(
                // 对标 CC Edit：恰命中一次（hits!=1 报错且不落盘的真行为）+ 读后改
                "edit_file",
                // 省往返口径（Claude Code Edit 工具同款）：已知确切原文直接改，
                // 失配被拒是廉价且安全的——届时再读文件带上下文重试
                "Replace an exact target string in an existing file (echoes a \
unified diff). The edit succeeds only when `old` matches exactly once; when it does \
not match exactly once the edit is rejected and the error reports the match count, \
so nothing is written. If you already know the exact text to replace, edit directly \
without re-reading the file — a rejected mismatch is cheap and safe; otherwise read \
the file first to copy the exact text, indentation included.",
                move |ctx: Arc<dyn ToolContext>, args: Value| {
                    let root = root.clone();
                    let resolver = resolver.clone();
                    let locks = locks.clone();
                    let gov = gov.clone();
                    async move {
                        let root = effective_root(&root, resolver.as_ref(), ctx.session_id());
                        let rel = args
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let old = args.get("old").and_then(|v| v.as_str()).unwrap_or_default();
                        let new = args.get("new").and_then(|v| v.as_str()).unwrap_or_default();
                        let path = resolve(&root, rel).map_err(crate::builtin::err::input_err)?;
                        let _guard = locks.lock(&path).await;
                        let before = std::fs::read_to_string(&path)
                            .map_err(|e| crate::builtin::err::input_err(e.to_string()))?;
                        let hits = before.matches(old).count();
                        if hits != 1 {
                            return Err(crate::builtin::err::input_err(format!(
                                "Target string matched {hits} times; exactly 1 match is required"
                            )));
                        }
                        let after = before.replace(old, new);
                        crate::atomic_write(&path, after.as_bytes())
                            .map_err(|e| crate::builtin::err::internal_err(e.to_string()))?;
                        let diff = unified_diff(&before, &after);
                        // path（后端联动批 4）：同 write_file——产物桥读文件锚
                        Ok(json!({
                            "diff": gov.govern(&diff),
                            "path": rel,
                        }))
                    }
                },
            )
            .with_effect(ToolEffect::NonIdempotent)
            .with_parameters_schema::<EditFileArgs>(),
        ));
    }

    // glob_files
    {
        let root = root.clone();
        let resolver = root_resolver.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new(
                // 对标 CC Glob：模式示例 / limit 截断语义（默认 200）。注意不写
                // "sorted by modification time"——本实现按 glob 遍历顺序返回，
                // 声明面对真行为校准，不照抄 CC
                "glob_files",
                "List workspace files matching a glob pattern relative to the \
workspace root (e.g. \"src/**/*.rs\"). Returns up to `limit` paths (default 200); a \
truncated result means you should narrow the pattern or raise the limit.",
                move |ctx: Arc<dyn ToolContext>, args: Value| {
                    let root = root.clone();
                    let resolver = resolver.clone();
                    let gov = gov.clone();
                    async move {
                        let root = effective_root(&root, resolver.as_ref(), ctx.session_id());
                        let pattern = args
                            .get("pattern")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let limit =
                            args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
                        let full = glob_pattern(&root, pattern);
                        let canon_root = root.canonicalize().ok();
                        let mut hits = Vec::new();
                        for entry in glob::glob(&full)
                            .map_err(|e| crate::builtin::err::input_err(e.to_string()))?
                        {
                            let Ok(p) = entry else { continue };
                            if !within_root(&root, &p, canon_root.as_deref()) {
                                continue;
                            }
                            // relativize 双形态（词法失配走 canonical 兜底——glob 相对
                            // root 复现测试锁定）：失配条目显式跳过不再静默吞掉
                            let Some(rel) = relativize(&root, &p, canon_root.as_deref()) else {
                                continue;
                            };
                            hits.push(gov.govern(rel.to_string_lossy().as_ref()));
                            if hits.len() >= limit {
                                break;
                            }
                        }
                        Ok(json!({ "matches": hits }))
                    }
                },
            )
            .with_read_only(true)
            .with_concurrency_safe(true)
            .with_effect(ToolEffect::ReadOnly)
            .with_parameters_schema::<GlobFilesArgs>(),
        ));
    }

    // grep_files
    {
        let root = root.clone();
        let resolver = root_resolver.clone();
        let gov = governor.clone();
        out.push(Arc::new(
            FunctionTool::new(
                "grep_files",
                "Search file contents line by line with a regular \
expression, optionally limited to files matching a glob (default \"**/*\"). Returns up to \
`limit` matches (default 100) with path, line number and a 200-character snippet; a result \
at the limit means the pattern was too broad — narrow the pattern or glob instead of \
assuming these are all matches. Prefer this over running grep in the shell.",
                move |ctx: Arc<dyn ToolContext>, args: Value| {
                    let root = root.clone();
                    let resolver = resolver.clone();
                    let gov = gov.clone();
                    async move {
                        let root = effective_root(&root, resolver.as_ref(), ctx.session_id());
                        let pattern = args
                            .get("pattern")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let re = regex::Regex::new(pattern)
                            .map_err(|e| crate::builtin::err::input_err(e.to_string()))?;
                        let sub = args.get("glob").and_then(|v| v.as_str()).unwrap_or("**/*");
                        let limit =
                            args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
                        let mut hits = Vec::new();
                        let full = glob_pattern(&root, sub);
                        let canon_root = root.canonicalize().ok();
                        for entry in glob::glob(&full)
                            .map_err(|e| crate::builtin::err::input_err(e.to_string()))?
                        {
                            let Ok(p) = entry else { continue };
                            if !p.is_file() {
                                continue;
                            }
                            // 前置校验：`..` 穿越的遍历结果不读、不回显（strip_prefix 兜不住字面 `..`）
                            if !within_root(&root, &p, canon_root.as_deref()) {
                                continue;
                            }
                            let Ok(text) = std::fs::read_to_string(&p) else {
                                continue;
                            };
                            for (i, line) in text.lines().enumerate() {
                                if re.is_match(line) {
                                    let governed = gov.govern(line);
                                    hits.push(json!({
                                        "path": gov.govern(
                                            relativize(&root, &p, canon_root.as_deref())
                                                .map(|rel| rel.to_string_lossy().to_string())
                                                .unwrap_or_default()
                                                .as_str(),
                                        ),
                                        "line": i + 1,
                                        "text": governed.chars().take(200).collect::<String>(),
                                    }));
                                    if hits.len() >= limit {
                                        return Ok(json!({ "matches": hits }));
                                    }
                                }
                            }
                        }
                        Ok(json!({ "matches": hits }))
                    }
                },
            )
            .with_read_only(true)
            .with_concurrency_safe(true)
            .with_effect(ToolEffect::ReadOnly)
            .with_parameters_schema::<GrepFilesArgs>(),
        ));
    }

    out
}
