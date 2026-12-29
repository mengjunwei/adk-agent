//! excluded 文件遍历：种子复制（新建 worktree 时）与 mtime 基线对比（收尾时）
//! 共用同一套「什么算 excluded 文件」的口径——与 `.git/info/exclude` 三处同源
//! （lib.rs 的清单常量），口径漂移会导致「git 忽略了但 walk 当普通文件」类 bug。
//! cortex `crates/worktree/src/walk.rs` 的直移面（零语义改动）。

use std::path::Path;
use std::path::PathBuf;

use util::AppResult;

use crate::BINARY_SUFFIX_EXCLUDES;
use crate::BUILD_DIR_EXCLUDES;
use crate::FRAMEWORK_EXCLUDES;

/// 遍历深度上限（对齐快照 MAX_SNAPSHOT_DEPTH=64：防病态深层目录把递归栈打爆）。
const MAX_WALK_DEPTH: usize = 64;

/// excluded 文件条目（相对路径统一用 `/` 分隔，与 git 输出同格式，跨平台可比）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct ExcludedEntry {
    pub p: String,
    pub mtime_ns: i64,
    pub size: u64,
}

/// 文件名是否命中大二进制后缀（大小写不敏感）。
pub(crate) fn is_binary_suffix(name: &str) -> bool {
    let lower = name.to_lowercase();
    BINARY_SUFFIX_EXCLUDES.iter().any(|s| lower.ends_with(s))
}

fn is_build_dir(name: &str) -> bool {
    BUILD_DIR_EXCLUDES
        .iter()
        .any(|d| name.eq_ignore_ascii_case(d))
}

fn is_framework_name(name: &str) -> bool {
    FRAMEWORK_EXCLUDES.contains(&name)
}

/// 递归收集目录下的 excluded **文件**（不进构建目录/框架目录，不跟随 symlink，
/// 超深截断）。`on_file` 回调拿到 (磁盘绝对路径, 相对 posix 路径)。
pub(crate) fn walk_excluded_files(
    base: &Path,
    mut on_file: impl FnMut(&Path, String),
) -> AppResult<()> {
    walk_inner(base, base, 0, &mut on_file)
}

fn walk_inner(
    base: &Path,
    dir: &Path,
    depth: usize,
    on_file: &mut impl FnMut(&Path, String),
) -> AppResult<()> {
    if depth > MAX_WALK_DEPTH {
        tracing::warn!(
            "[worktree] excluded 遍历深度超上限 {}: {}",
            MAX_WALK_DEPTH,
            dir.display()
        );
        return Ok(());
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()), // 目录中途被删/不可读：跳过
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue; // 链接本体不种子不回写（对齐快照/回写「symlink 不落地」语义）
        }
        if ft.is_dir() {
            if is_build_dir(&name_str) || is_framework_name(&name_str) || name_str == ".git" {
                continue;
            }
            walk_inner(base, &entry.path(), depth + 1, on_file)?;
        } else if ft.is_file() && is_binary_suffix(&name_str) {
            let rel = pathdiff(base, &entry.path());
            on_file(&entry.path(), rel);
        }
    }
    Ok(())
}

/// 绝对路径 → base 相对 posix 路径（组件级拼接，保证 `/` 分隔）。
fn pathdiff(base: &Path, p: &Path) -> String {
    let rel = p.strip_prefix(base).unwrap_or(p);
    let mut out = String::new();
    for c in rel.components() {
        if let std::path::Component::Normal(s) = c {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&s.to_string_lossy());
        }
    }
    out
}

/// 收集目录下的 excluded 文件条目（基线快照用；排序保证序列化稳定）。
pub(crate) fn collect_excluded_entries(base: &Path) -> Vec<ExcludedEntry> {
    let mut out = Vec::new();
    let _ = walk_excluded_files(base, |abs, rel| {
        let Ok(m) = std::fs::metadata(abs) else {
            return;
        };
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        out.push(ExcludedEntry {
            p: rel,
            mtime_ns,
            size: m.len(),
        });
    });
    out.sort_by(|a, b| a.p.cmp(&b.p));
    out
}

/// 种子复制：worktree checkout 物化不出 excluded 文件（git 不跟踪），
/// 从共享区把大二进制成果复制进新 worktree——新会话才看得到既有成果
/// （构建产物目录不复制——可再生；`.adk-tmp`/`.git`/`.tool-results` 天然跳过）。
/// 目标已存在（含 symlink 占位）即跳过，绝不覆盖。
pub(crate) fn seed_excluded_files(main_dir: &Path, wt_dir: &Path) -> AppResult<()> {
    let mut copied = 0usize;
    walk_excluded_files(main_dir, |src, rel| {
        let dst: PathBuf = wt_dir.join(rel.split('/').collect::<PathBuf>());
        if std::fs::symlink_metadata(&dst).is_ok() {
            return; // 已存在不覆盖
        }
        if let Some(parent) = dst.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        // copy 失败（磁盘满/竞态删）不阻断建 worktree——warn，功能面是「可见性」非「正确性」
        match std::fs::copy(src, &dst) {
            Ok(_) => copied += 1,
            Err(e) => tracing::warn!("[worktree] excluded 种子复制失败 {}: {e}", dst.display()),
        }
    })?;
    if copied > 0 {
        tracing::info!("[worktree] excluded 种子复制 {copied} 项");
    }
    Ok(())
}
