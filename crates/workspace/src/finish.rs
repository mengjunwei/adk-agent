//! run 后收尾：分支 commit → 变更集回写 → 主线推进 → 保留现场，
//! 及失败语义（commit 失败不回写；半途崩溃由 pending-writeback 标记重放补齐）。
//! cortex `crates/worktree/src/finish.rs` 的移植面：错误出口 util::AppError、
//! 提交信息族 `adk …`、会话临时区约定 `.adk-tmp`（保留其下 `tool-results/`）。

use std::path::Path;
use std::path::PathBuf;

use util::AppError;
use util::AppResult;

use crate::GitOperation;
use crate::WorktreeManager;
use crate::git::git_output;
use crate::git::git_stdout;
use crate::walk;
use crate::walk::ExcludedEntry;

/// 标记文件（元数据区内，atomic tmp+rename 落盘）。
const MARKER: &str = "pending-writeback";
/// excluded 文件基线（上次收尾时的 path/mtime/size 清单）。
const BASELINE: &str = "excluded-baseline.json";

/// 待回写变更（op：C=新增/修改复制，D=删除同步）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct PendingChange {
    pub p: String,
    pub op: char,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Marker {
    v: u32,
    start_head: String,
    changes: Vec<PendingChange>,
}

/// 清 `.adk-tmp` 下除 `tool-results` 外的全部条目（best-effort，失败忽略）。
/// `tool-results/` 是工具结果落盘的跨 run 保留区——第 N 轮查到的结果第 N+1 轮可
/// `cp`（查值/同比/归因/出报告各是一轮是真实使用形态）；该目录由写入侧按条数/
/// 容量上限淘汰，随 worktree 回收。
fn clear_session_tmp(wt: &Path) {
    let tmp = wt.join(".adk-tmp");
    let Ok(entries) = std::fs::read_dir(&tmp) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() == "tool-results" {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

/// 收尾主流程（同步）。返回报告；硬失败（commit 失败/worktree 缺失）Err 上抛——
/// 调用方 warn 留痕、保留现场（失败语义）。`reports` = 共享区 `reports/` 清理策略。
pub(crate) fn finish_run(
    mgr: &WorktreeManager,
    main_dir: &Path,
    pid: &str,
    sid: &str,
    run_label: &str,
    reports: ReportsPolicy,
) -> AppResult<crate::FinishReport> {
    let wt = mgr.worktree_dir(pid, sid);
    let meta = mgr.meta_dir(pid, sid);
    if !wt.join(".git").exists() {
        return Err(AppError::Internal(format!(
            "会话 worktree 缺失，无法收尾: {}",
            wt.display()
        )));
    }
    let mut report = crate::FinishReport::default();

    // 0. 清会话临时区（worktree 内 .adk-tmp 是本会话专属；exclude 也兜底）。
    clear_session_tmp(&wt);

    // 1. add -A + 大文件防线/symlink 出列
    let evicted = crate::stage_with_guard(&wt, mgr.large_file_bytes)?;
    report.evicted = evicted.iter().map(|p| p.to_string()).collect();

    // 2. 变更清单（三来源并集）——刻意不依赖 commit parent 链
    //    （中断轮增量自然并入；收历史压平分支后机制照常工作）
    let start_head = git_stdout(&wt, ["rev-parse", "HEAD"])?;
    let mut changes: Vec<PendingChange> = Vec::new();
    // 来源一：index vs HEAD（staged 新增/修改/删除）—— --no-renames 让
    // 改名落成「旧 D + 新 A」成对出现，删除同步天然正确（rename 检测开启会
    // 吞掉旧路径）。NUL 分隔防换行/特殊字符文件名错乱。
    let staged = git_output(
        &wt,
        GitOperation::WorkingTree,
        [
            "diff",
            "--cached",
            "--no-renames",
            "--name-status",
            "-z",
            "HEAD",
        ],
    )?;
    parse_name_status(&staged.stdout, &mut changes);
    let has_staged = !changes.is_empty();
    // 来源二：大文件/symlink 出列清单（防线不能吞成果）
    for p in &evicted {
        if let Some(rel) = to_git_rel(&wt, p) {
            changes.push(PendingChange { p: rel, op: 'C' });
        }
    }
    // 来源三：excluded 文件 mtime 基线对比（exclude 的文件 git diff 看不到——
    // 不补齐则 agent 对模型/数据集类文件的修改丢失送达通道）
    let baseline_path = meta.join(BASELINE);
    let (excluded_changes, new_baseline) = baseline_compare(&wt, &baseline_path)?;
    changes.extend(excluded_changes);
    // 去重（同路径 staged 优先）
    dedup(&mut changes);

    // 3. 写 pending-writeback 标记（commit 前落盘：覆盖「已 commit 未回写」与
    //    「已回写未主线推进」两个崩溃窗；清单内嵌，重放不必重算也不依赖分支历史）
    write_marker(
        &meta,
        &Marker {
            v: 1,
            start_head,
            changes: changes.clone(),
        },
    )?;

    // 4. 分支 commit（无 tracked 变更则跳过）
    if has_staged {
        match git_output(
            &wt,
            GitOperation::WorkingTree,
            [
                "commit",
                "--quiet",
                "-m",
                &format!("adk session {sid} run {run_label}"),
            ],
        ) {
            Ok(_) => report.committed = true,
            Err(e) => {
                // 失败语义：不回写，删标记（防下轮误重放），现场保留
                let _ = std::fs::remove_file(meta.join(MARKER));
                return Err(AppError::Internal(format!("收尾分支 commit 失败: {e}")));
            }
        }
    }

    // 5. 变更集回写（不是全量覆盖；逐文件原子落盘；symlink 跳过防外泄）
    let mut warned = Vec::new();
    report.written_back = apply_changes_wt(mgr, main_dir, &wt, pid, sid, &changes, &mut warned);
    report.warned = warned;
    // 回写出现错误 → 保留标记 + 跳过主线推进，下轮 acquire 重放补齐（标记 = 未送达清单）
    let has_error = report.warned.iter().any(|w| w.starts_with("ERR"));
    // 5.5 共享区 reports/ 配额/保留：回写之后、主线推进之前——删除随下面的 add -A 进 sync
    // commit，新建的 worktree 不会再检出被淘汰的报告，项目快照也不被它们撑爆
    let pruned = prune_reports(main_dir, reports, std::time::SystemTime::now());
    if !pruned.removed.is_empty() {
        tracing::info!(
            "[worktree] reports 清理 project={pid}: {} 个目录, 释放 {} B, 剩余 {} B",
            pruned.removed.len(),
            pruned.freed_bytes,
            pruned.kept_bytes
        );
    }
    report.reports_pruned = pruned.removed;
    if !has_error {
        // 6. 主线推进（共享区权威状态；撞 index.lock 重试一次）
        let mut adv_warned = Vec::new();
        advance_main(main_dir, sid, &mut adv_warned);
        report.warned.append(&mut adv_warned);
        // 主线推进失败同样保留标记（重放含推进步骤）
        if !report.warned.iter().any(|w| w.starts_with("ERR")) {
            let _ = std::fs::remove_file(meta.join(MARKER));
            // 7. 基线与空闲数据源落盘（均 atomic tmp+rename）
            write_baseline(&baseline_path, &new_baseline);
            mgr.write_last_finish(pid, sid);
        }
    }
    Ok(report)
}

/// 复用分支时的补收尾：按标记清单回写 + 主线推进，成功后删标记。
pub(crate) fn replay_pending_writeback(
    mgr: &WorktreeManager,
    main_dir: &Path,
    pid: &str,
    sid: &str,
) -> AppResult<bool> {
    let meta = mgr.meta_dir(pid, sid);
    let Some(marker) = read_marker(&meta) else {
        return Ok(false);
    };
    let wt = mgr.worktree_dir(pid, sid);
    if !wt.join(".git").exists() {
        // worktree 已被回收而标记残留（复合崩溃）：无法复制源文件，删标记 warn
        tracing::warn!(
            "[worktree] pending-writeback 标记存在但 worktree 已缺失 {sid}——\
             该批变更未送达共享区(分支轨迹可能仍有,见 git log)"
        );
        let _ = std::fs::remove_file(meta.join(MARKER));
        return Ok(true);
    }
    tracing::warn!(
        "[worktree] 发现 pending-writeback 标记 {sid}（上轮收尾半途崩溃），补回写 {} 项",
        marker.changes.len()
    );
    let mut warned = Vec::new();
    let n = apply_changes_wt(mgr, main_dir, &wt, pid, sid, &marker.changes, &mut warned);
    for w in &warned {
        tracing::warn!("[worktree] 补回写告警 {sid}: {w}");
    }
    if !warned.iter().any(|w| w.starts_with("ERR")) {
        let mut adv = Vec::new();
        advance_main(main_dir, sid, &mut adv);
        for w in &adv {
            tracing::warn!("[worktree] 补收尾主线推进告警 {sid}: {w}");
        }
        if !adv.iter().any(|w| w.starts_with("ERR")) {
            let _ = std::fs::remove_file(meta.join(MARKER));
            mgr.write_last_finish(pid, sid);
        }
    }
    tracing::info!("[worktree] 补回写完成 {sid}: {n} 项");
    Ok(true)
}

pub(crate) fn read_marker(meta: &Path) -> Option<Marker> {
    let raw = std::fs::read_to_string(meta.join(MARKER)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 锁内判定用（返回 bool，不暴露私有类型）。
pub(crate) fn has_marker(meta: &Path) -> bool {
    read_marker(meta).is_some()
}

fn write_marker(meta: &Path, marker: &Marker) -> AppResult<()> {
    std::fs::create_dir_all(meta)
        .map_err(|e| AppError::Internal(format!("创建元数据区失败: {e}")))?;
    let tmp = meta.join(format!("{MARKER}.part"));
    let raw = serde_json::to_string(marker)
        .map_err(|e| AppError::Internal(format!("标记序列化失败: {e}")))?;
    std::fs::write(&tmp, raw).map_err(|e| AppError::Internal(format!("写标记失败: {e}")))?;
    std::fs::rename(&tmp, meta.join(MARKER))
        .map_err(|e| AppError::Internal(format!("标记原子落盘失败: {e}")))?;
    Ok(())
}

/// 解析 `git diff --cached --no-renames --name-status -z`：
/// `-z` 下每个条目是 `X\0path\0`（无 rename 配对）。A/M/T/R→C（复制），D→D。
fn parse_name_status(stdout: &[u8], out: &mut Vec<PendingChange>) {
    let mut fields = stdout.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(status) = fields.next() {
        let Some(path) = fields.next() else { break };
        let status = status.first().copied().unwrap_or(b'M');
        let op = if status == b'D' { 'D' } else { 'C' };
        if let Ok(rel) = std::str::from_utf8(path) {
            out.push(PendingChange {
                p: rel.to_owned(),
                op,
            });
        } else {
            tracing::warn!("[worktree] 跳过非 UTF-8 路径的变更条目(回写不可编码)");
        }
    }
}

/// worktree 绝对路径 → git 仓库相对 posix 路径（evicted 清单用）。
fn to_git_rel(wt: &Path, abs: &str) -> Option<String> {
    let abs_path = Path::new(abs);
    let rel = abs_path.strip_prefix(wt).ok()?;
    let mut out = String::new();
    for c in rel.components() {
        if let std::path::Component::Normal(s) = c {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&s.to_string_lossy());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn dedup(changes: &mut Vec<PendingChange>) {
    let mut seen = std::collections::HashSet::new();
    changes.retain(|c| seen.insert(c.p.clone()));
}

/// excluded 文件基线对比：返回 (变更清单, 新基线)。目录类条目天然不在
/// walk 产物内（walk 只产文件）——「目录类跳过对比也跳过回写」语义自然成立。
fn baseline_compare(
    wt: &Path,
    baseline_path: &Path,
) -> AppResult<(Vec<PendingChange>, Vec<ExcludedEntry>)> {
    let old: Vec<ExcludedEntry> = std::fs::read_to_string(baseline_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut new: Vec<ExcludedEntry> = Vec::new();
    walk::walk_excluded_files(wt, |abs, rel| {
        let Ok(m) = std::fs::metadata(abs) else {
            return;
        };
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        new.push(ExcludedEntry {
            p: rel,
            mtime_ns,
            size: m.len(),
        });
    })?;
    new.sort_by(|a, b| a.p.cmp(&b.p));
    let old_map: std::collections::HashMap<&str, &ExcludedEntry> =
        old.iter().map(|e| (e.p.as_str(), e)).collect();
    let new_map: std::collections::HashMap<&str, &ExcludedEntry> =
        new.iter().map(|e| (e.p.as_str(), e)).collect();
    let mut changes = Vec::new();
    for e in &new {
        match old_map.get(e.p.as_str()) {
            None => changes.push(PendingChange {
                p: e.p.clone(),
                op: 'C',
            }),
            Some(o) if o.mtime_ns != e.mtime_ns || o.size != e.size => {
                changes.push(PendingChange {
                    p: e.p.clone(),
                    op: 'C',
                });
            }
            _ => {}
        }
    }
    for o in &old {
        if !new_map.contains_key(o.p.as_str()) {
            changes.push(PendingChange {
                p: o.p.clone(),
                op: 'D',
            });
        }
    }
    Ok((changes, new))
}

pub(crate) fn write_baseline(path: &Path, entries: &[ExcludedEntry]) {
    let Some(parent) = path.parent() else { return };
    let _ = std::fs::create_dir_all(parent);
    let tmp = path.with_extension("part");
    if let Ok(raw) = serde_json::to_string(entries)
        && std::fs::write(&tmp, raw).is_ok()
    {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// 变更集回写（finish 与 replay 共用）的临时文件名全局原子发号器：
/// 同 project 两个 finish 可并发（各自 run 独立），共享 .tmp-writeback
/// 目录——局部 counter 会撞名互踩 rename（A 把 B 的内容搬到 A 的目标 =
/// 数据错乱）。文件名缀进程号 + 全局号 + 会话，进程内/跨调用不碰撞。
static UNIQUE_CTR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_tmp_name(tmp_dir: &Path, pid: &str, sid: &str) -> PathBuf {
    let n = UNIQUE_CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tmp_dir.join(format!("wb-{pid}-{sid}-{}-{n}.part", std::process::id()))
}

/// 变更集回写（finish 与 replay 共用）。逐条：
/// - 路径安全校验（拒绝对路径/`..`/框架文件——防穿越与代际号污染）；
/// - C：symlink 一律跳过（跟随链接会把宿主任意文件读进共享区，成为 agent 的
///   数据外泄通道——框架层不能亲手搬）；临时文件 + rename 原子落盘
///   （临时文件名全局唯一，防并发 finish 互踩）；目标目录形态错配先移除再落盘
///   （防 rename 撞目录永久卡标记）；
/// - D：删除同步（防续拿旧基线把并行会话成果「时间倒流」覆盖回去）；
///   目标目录形态兜底 remove_dir_all。
///
/// 返回成功写入数；失败以 `ERR`/`WARN` 前缀进 warned（ERR = 硬失败，调用方保留标记）。
pub(crate) fn apply_changes_wt(
    mgr: &WorktreeManager,
    main_dir: &Path,
    wt_dir: &Path,
    pid: &str,
    sid: &str,
    changes: &[PendingChange],
    warned: &mut Vec<String>,
) -> usize {
    let tmp_dir = mgr.writeback_tmp_dir(pid);
    if let Err(e) = std::fs::create_dir_all(&tmp_dir) {
        warned.push(format!("ERR 回写临时区不可写 {}: {e}", tmp_dir.display()));
        return 0;
    }
    let mut written = 0usize;
    for c in changes {
        if !is_safe_rel(&c.p) {
            warned.push(format!("WARN 跳过不安全回写路径: {:?}", c.p));
            continue;
        }
        let rel_components: PathBuf = c.p.split('/').collect();
        let dst = main_dir.join(&rel_components);
        match c.op {
            'D' => {
                // 目标可能是目录形态（agent 把文件换成了目录）：remove_file 失败
                // 时兜底 remove_dir_all——否则永久 ERR 卡标记
                match std::fs::remove_file(&dst) {
                    Ok(()) => written += 1,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => written += 1,
                    Err(_) => match std::fs::remove_dir_all(&dst) {
                        Ok(()) => written += 1,
                        Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => written += 1,
                        Err(e2) => warned.push(format!("ERR 删除同步失败 {}: {e2}", dst.display())),
                    },
                }
            }
            _ => {
                let src = wt_dir.join(&rel_components);
                let sm = match std::fs::symlink_metadata(&src) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        // 源已不在（agent 收尾间隙删除）：视为已同步
                        written += 1;
                        continue;
                    }
                    Err(e) => {
                        warned.push(format!("ERR 读取回写源失败 {}: {e}", src.display()));
                        continue;
                    }
                };
                if sm.file_type().is_symlink() {
                    // 防外泄：不跟随链接（链接本体经回写均不落地，语义一致）
                    warned.push(format!("WARN 跳过 symlink 回写(防外泄): {}", c.p));
                    continue;
                }
                if !sm.is_file() {
                    warned.push(format!("WARN 跳过非文件条目: {}", c.p));
                    continue;
                }
                if let Some(parent) = dst.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    warned.push(format!("ERR 建父目录失败 {}: {e}", parent.display()));
                    continue;
                }
                let tmp = unique_tmp_name(&tmp_dir, pid, sid);
                if let Err(e) = std::fs::copy(&src, &tmp) {
                    warned.push(format!("ERR 复制失败 {}: {e}", src.display()));
                    let _ = std::fs::remove_file(&tmp);
                    continue;
                }
                // 目标若是目录形态（agent 把目录换成了文件）：rename 会失败——
                // 先移除目录再落盘（同 ERR 卡标记问题）
                if dst.symlink_metadata().is_ok() && std::fs::remove_file(&dst).is_err() {
                    let _ = std::fs::remove_dir_all(&dst);
                }
                if let Err(e) = std::fs::rename(&tmp, &dst) {
                    warned.push(format!("ERR 原子落盘失败 {}: {e}", dst.display()));
                    let _ = std::fs::remove_file(&tmp);
                    continue;
                }
                written += 1;
            }
        }
    }
    written
}

/// 回写路径安全：相对、无 `..`、非框架文件（含 tool-results 落盘区——不回写）。
fn is_safe_rel(p: &str) -> bool {
    if p.is_empty() || p.starts_with('/') || p.starts_with('\\') {
        return false;
    }
    !p.split('/').any(|seg| {
        seg.is_empty()
            || seg == ".."
            || seg == ".adk-gen"
            || seg == ".adk-tmp"
            || seg == ".tool-results"
    })
}

/// 主线推进：回写完成后主仓库 add -A + commit（共享区权威状态）。
/// `adk sync {sid}`；并行收尾撞 index.lock 重试一次后按 ERR warn 上抛
/// （调用方保留标记，下轮重放——不丢变更）。
pub(crate) fn advance_main(main_dir: &Path, sid: &str, warned: &mut Vec<String>) {
    advance_main_with(main_dir, &format!("adk sync {sid}"), warned);
}

/// [`advance_main`] 的通用版：任意提交信息（reports 清理等主线侧维护复用）。
fn advance_main_with(main_dir: &Path, message: &str, warned: &mut Vec<String>) {
    for attempt in 0..2 {
        if git_output(main_dir, GitOperation::WorkingTree, ["add", "-A"]).is_err() {
            warned.push("ERR 主线推进 add -A 失败".to_owned());
            return;
        }
        if git_output(
            main_dir,
            GitOperation::WorkingTree,
            ["diff", "--cached", "--quiet"],
        )
        .is_ok()
        {
            return; // 无变化（并发收尾已被他方推进）：幂等成功
        }
        match git_output(
            main_dir,
            GitOperation::WorkingTree,
            ["commit", "--quiet", "-m", message],
        ) {
            Ok(_) => return,
            Err(e) => {
                let msg = e.to_string();
                let locked = msg.contains("index.lock") || msg.contains("File exists");
                if locked && attempt == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    continue;
                }
                warned.push(format!("ERR 主线推进 commit 失败: {msg}"));
                return;
            }
        }
    }
}

/// 共享区 `reports/` 清理策略（`projects/{pid}/reports/`，由 `[workspace]` 派生）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReportsPolicy {
    /// 总量上限（字节）：超出按最后修改时间淘汰最旧的子目录，最新一个恒保留。0 = 不设上限
    pub max_bytes: u64,
    /// 保留时长（秒）：子目录最后修改时间早于 now − retention 的整目录删除。0 = 不按时间清理
    pub retention_secs: u64,
}

/// 一次清理的结果
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReportsPrune {
    /// 被删除的子目录名（`reports/` 下）
    pub removed: Vec<String>,
    /// 释放字节数
    pub freed_bytes: u64,
    /// 清理后剩余字节数
    pub kept_bytes: u64,
}

/// 共享区 `reports/` 配额与保留：先删超过保留期的，再在总量超上限时从**最旧**开始淘汰，
/// 直到 ≤ 上限；最新一个子目录恒保留（本轮刚回写的报告不会被自己挤掉）。
/// 「最后修改时间」取目录内文件 mtime 最大值（不跟 symlink）。只动共享区文件，不动 git——
/// 调用方随后 `add -A` + commit 把删除记进主线（见 [`commit_main_changes`]）。
pub fn prune_reports(
    main_dir: &Path,
    policy: ReportsPolicy,
    now: std::time::SystemTime,
) -> ReportsPrune {
    let reports = main_dir.join("reports");
    // 策略全关：不扫（每个 run 收尾都会调，省掉全树 stat）
    if policy.max_bytes == 0 && policy.retention_secs == 0 {
        return ReportsPrune::default();
    }
    let Ok(rd) = std::fs::read_dir(&reports) else {
        return ReportsPrune::default();
    };
    let mut entries: Vec<(std::path::PathBuf, u64, std::time::SystemTime)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        // 顶层 symlink 不跟（统计会算到目标、删除只删链接本身，二者不一致）
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let (bytes, newest) = dir_stat(&path);
        entries.push((path, bytes, newest));
    }
    // 最旧在前；mtime 相同按名字稳定排序
    entries.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| a.0.file_name().cmp(&b.0.file_name()))
    });
    let total: u64 = entries.iter().map(|e| e.1).sum();
    let mut out = ReportsPrune {
        kept_bytes: total,
        ..Default::default()
    };
    let keep_at_least = usize::from(!entries.is_empty());
    let retention_cutoff = if policy.retention_secs > 0 {
        now.checked_sub(std::time::Duration::from_secs(policy.retention_secs))
    } else {
        None
    };
    let mut remaining = entries.len();
    let over_quota = policy.max_bytes > 0 && out.kept_bytes > policy.max_bytes;
    for (path, bytes, newest) in &entries {
        if remaining <= keep_at_least {
            break;
        }
        let expired = retention_cutoff.is_some_and(|c| *newest < c);
        let evict_oldest = over_quota && out.kept_bytes > policy.max_bytes;
        if !(expired || evict_oldest) {
            continue;
        }
        if std::fs::remove_dir_all(path).is_ok() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                out.removed.push(name.to_string());
            }
            out.freed_bytes += bytes;
            out.kept_bytes = out.kept_bytes.saturating_sub(*bytes);
            remaining -= 1;
        }
    }
    out
}

/// 目录递归统计：(总字节, 文件 mtime 最大值)。不跟符号链接。
fn dir_stat(dir: &Path) -> (u64, std::time::SystemTime) {
    let mut bytes = 0u64;
    let mut newest = std::time::UNIX_EPOCH;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                bytes += meta.len();
                if let Ok(m) = meta.modified() {
                    newest = newest.max(m);
                }
            }
        }
    }
    (bytes, newest)
}

/// 把共享区当前的全部变更（含删除）提交进主线：`add -A` → 无变化即成功 → commit（撞
/// index.lock 重试一次）。[`advance_main`] 的通用版，供 reports 清理等「主线侧维护」复用。
pub fn commit_main_changes(main_dir: &Path, message: &str) -> Result<(), String> {
    let mut warned = Vec::new();
    advance_main_with(main_dir, message, &mut warned);
    warned.into_iter().next().map_or(Ok(()), Err)
}
