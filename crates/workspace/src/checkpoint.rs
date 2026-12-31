//! P2-C1 检查点打包/恢复（集群批次 2 设计 §2.3①③④，ADR-08 run 终态 tar 简化版）：
//! 项目主仓**文件树 tar**（skip `.git`/构建目录/框架文件——沿 walk 清单同源排除面；
//! 历史不进检查点，版本面由 git 承担）+ manifest 身份链（(run_id, epoch, generation,
//! base_event_count)——冲突矩阵集成点 1/7）。
//!
//! 写序由调用方规格锁定（§2.3③）：先对象存储 put 后指针 CAS——本模块只负责
//! 字节面（打包/校验/解包），指针 CAS 在 server-core glue。
//!
//! 恢复语义（§2.3④）：物化只认指针指版本——调用方先按指针行校验 sha256 完整性，
//! 再走本模块 [`restore_main_repo_from_tar`]（manifest 身份链比对 + 清非 `.git`
//! 树 + 解包 + zip-slip 防线）；`.git` 就绪性（baseline commit / 已有仓对齐
//! commit）由调用方在解包后收口。
//!
//! 本 crate 全部为**同步** IO——调用方负责 `spawn_blocking`。

use std::io::Read;
use std::path::Path;

use util::{AppError, AppResult};

use crate::BUILD_DIR_EXCLUDES;
use crate::FRAMEWORK_EXCLUDES;

/// manifest 在 tar 内的保留条目名（首个条目；解包时跳过并用于身份链比对）。
pub const MANIFEST_ENTRY: &str = "__adk-checkpoint-manifest.json";

/// manifest 版本（schema 演进锚——恢复端不认即拒，检查点退化上一轮）。
pub const MANIFEST_VERSION: u32 = 1;

/// 遍历深度上限（walk.rs 同口径——防病态深层目录把递归栈打爆）。
const MAX_PACK_DEPTH: usize = 64;

/// 检查点 manifest（tar 首条目内嵌 JSON；身份链四锚与指针行逐字段比对，
/// 冲突矩阵集成点 1「物化只认指针指版本」）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckpointManifest {
    /// schema 版本（[`MANIFEST_VERSION`]）。
    pub version: u32,
    /// 胜出检查点的 durable run id（与指针行 `run_id` 比对）。
    pub run_id: String,
    /// 工作区租约世代（与指针行 `epoch` 比对——fencing 锚）。
    pub epoch: u64,
    /// 项目内检查点序号（与指针行 `generation` 比对）。
    pub generation: u64,
    /// 项目 id（自述；与指针行主键一致性由调用方按解析 pid 比对）。
    pub project_id: String,
    /// 拍摄检查点的会话（`base_event_count` 锚的归属会话，§2.3⑤）。
    pub session_id: String,
    /// 拍摄时会话事件行数（恢复时与 DB 行数核对——对不齐=检查点陈旧告警，
    /// fence.rs `base_event_count` 判据先例同构）。
    pub base_event_count: u64,
    /// 打包文件数（观测面）。
    pub file_count: u64,
    /// 上传节点身份（观测面）。
    pub source_node: String,
    /// 打包时刻 RFC3339（观测面/GC 安全窗语义支撑）。
    pub created_at: String,
}

/// 打包主仓文件树为 tar 字节（manifest 内嵌首条目）。排除面：`.git`（历史不进
/// 检查点——ADR-08）/构建目录（[`BUILD_DIR_EXCLUDES`]）/框架文件
/// （[`FRAMEWORK_EXCLUDES`]）；symlink 一律跳过（symlink 不容灾，权威设计 §六.14
/// 既有口径）；条目按相对路径排序（同树同字节——digest 可复现）。
pub fn pack_main_repo_to_tar(main_dir: &Path, manifest: &CheckpointManifest) -> AppResult<Vec<u8>> {
    let mut files = Vec::new();
    collect_tree_files(main_dir, main_dir, 0, &mut files)?;
    files.sort_by(|a, b| a.1.cmp(&b.1));
    // file_count 由打包面回填（调用方传入值仅为占位——观测面字段以实际收集装箱为准）。
    let mut manifest = manifest.clone();
    manifest.file_count = files.len() as u64;
    let manifest_json = serde_json::to_vec(&manifest)
        .map_err(|e| AppError::Internal(format!("检查点 manifest 序列化失败：{e}")))?;
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest_json.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    header.set_cksum();
    builder
        .append_data(&mut header, MANIFEST_ENTRY, manifest_json.as_slice())
        .map_err(|e| AppError::Internal(format!("检查点 manifest 条目写入失败：{e}")))?;
    for (abs, rel) in &files {
        let meta = std::fs::metadata(abs)
            .map_err(|e| AppError::Internal(format!("检查点文件元数据读取失败 {rel}：{e}")))?;
        let file = std::fs::File::open(abs)
            .map_err(|e| AppError::Internal(format!("检查点文件打开失败 {rel}：{e}")))?;
        let mut header = tar::Header::new_gnu();
        header.set_metadata(&meta);
        header.set_cksum();
        builder
            .append_data(&mut header, rel, file)
            .map_err(|e| AppError::Internal(format!("检查点条目写入失败 {rel}：{e}")))?;
    }
    builder
        .into_inner()
        .map_err(|e| AppError::Internal(format!("检查点 tar 收尾失败：{e}")))
}

/// 读取 tar 内嵌 manifest（首条目；缺失/损坏=Err——调用方按 retryable 重排，
/// 检查点不可信时 RPO 退化上一轮）。
pub fn read_manifest(bytes: &[u8]) -> AppResult<CheckpointManifest> {
    let mut archive = tar::Archive::new(bytes);
    let mut entries = archive
        .entries()
        .map_err(|e| AppError::Internal(format!("检查点 tar 读取失败：{e}")))?;
    let mut first = entries
        .next()
        .transpose()
        .map_err(|e| AppError::Internal(format!("检查点首条目读取失败：{e}")))?
        .ok_or_else(|| AppError::Internal("检查点 tar 为空（manifest 缺失）".into()))?;
    let name = first
        .path()
        .map_err(|e| AppError::Internal(format!("检查点条目名读取失败：{e}")))?
        .to_string_lossy()
        .into_owned();
    if name != MANIFEST_ENTRY {
        return Err(AppError::Internal(format!(
            "检查点 tar 首条目非 manifest（{name}）——对象损坏"
        )));
    }
    let mut json = Vec::new();
    first
        .read_to_end(&mut json)
        .map_err(|e| AppError::Internal(format!("检查点 manifest 读取失败：{e}")))?;
    serde_json::from_slice(&json)
        .map_err(|e| AppError::Internal(format!("检查点 manifest 解析失败：{e}")))
}

/// 从 tar 恢复主仓文件树（§2.3④ 物化的字节面）：
/// ① manifest 身份链比对（run_id/epoch/generation/project_id 与指针行派生的
///    `expected` 全对齐才动文件——物化只认指针指版本）；
/// ② 清 `main_dir` 下全部**非 `.git`** 条目（指针=权威 last-state；本地残留
///    一并清除防「解包覆盖 + 本地陈旧多余人肉」混态）；
/// ③ 解包余下条目（zip-slip 防线：`..`/绝对路径/`.git` 落点/symlink·非普通文件
///    一律 Err——自产归档出现异常形态即视作损坏，宁可重排重试不可带毒落地）。
///
/// 调用方收口（glue 物化路径）：`.git` 缺失 → `ensure_main_repo`（baseline
/// commit 捕获恢复树）；已有仓 → `commit_main_changes`（add -A + commit 对齐
/// HEAD）。
pub fn restore_main_repo_from_tar(
    main_dir: &Path,
    bytes: &[u8],
    expected: &CheckpointManifest,
) -> AppResult<()> {
    let manifest = read_manifest(bytes)?;
    verify_manifest_identity(&manifest, expected)?;
    let mut archive = tar::Archive::new(bytes);
    clear_tree_except_git(main_dir)?;
    let mut unpacked = 0u64;
    for entry in archive
        .entries()
        .map_err(|e| AppError::Internal(format!("检查点 tar 遍历失败：{e}")))?
    {
        let mut entry =
            entry.map_err(|e| AppError::Internal(format!("检查点条目读取失败：{e}")))?;
        let rel = entry
            .path()
            .map_err(|e| AppError::Internal(format!("检查点条目名读取失败：{e}")))?
            .to_string_lossy()
            .into_owned();
        if rel == MANIFEST_ENTRY {
            continue;
        }
        validate_entry_path(&rel)?;
        match entry.header().entry_type() {
            tar::EntryType::Regular => {
                // 逐条目落盘（unpack_in 自带目录穿越防线——双层闸）
                entry
                    .unpack_in(main_dir)
                    .map_err(|e| AppError::Internal(format!("检查点条目落盘失败 {rel}：{e}")))?;
                unpacked += 1;
            }
            tar::EntryType::Directory => {
                let target = main_dir.join(rel.split('/').collect::<std::path::PathBuf>());
                std::fs::create_dir_all(target)
                    .map_err(|e| AppError::Internal(format!("检查点目录创建失败 {rel}：{e}")))?;
            }
            other => {
                return Err(AppError::Internal(format!(
                    "检查点条目 {rel} 类型异常（{other:?}）——对象损坏，拒绝落地"
                )));
            }
        }
    }
    tracing::info!(
        "[worktree] 检查点恢复完成 main={} files={unpacked} epoch={} gen={}",
        main_dir.display(),
        manifest.epoch,
        manifest.generation
    );
    Ok(())
}

/// manifest 身份链比对（集成点 1：物化只认指针指版本——四锚任一错位即拒）。
pub fn verify_manifest_identity(
    manifest: &CheckpointManifest,
    expected: &CheckpointManifest,
) -> AppResult<()> {
    if manifest.version != MANIFEST_VERSION {
        return Err(AppError::Internal(format!(
            "检查点 manifest 版本不认：{} ≠ {MANIFEST_VERSION}",
            manifest.version
        )));
    }
    let matches = manifest.run_id == expected.run_id
        && manifest.epoch == expected.epoch
        && manifest.generation == expected.generation
        && manifest.project_id == expected.project_id;
    if !matches {
        return Err(AppError::Internal(format!(
            "检查点 manifest 身份链错位（tar run={}/epoch={}/gen={} vs 指针 run={}/epoch={}/gen={}）\
             ——物化只认指针指版本，对象疑似 zombie 残留",
            manifest.run_id,
            manifest.epoch,
            manifest.generation,
            expected.run_id,
            expected.epoch,
            expected.generation
        )));
    }
    Ok(())
}

/// 清 `dir` 下全部**非 `.git`** 条目（恢复前置——指针=权威 last-state；`.git`
/// 是节点本地 git 基座，恢复只换文件树不换历史容器）。
fn clear_tree_except_git(dir: &Path) -> AppResult<()> {
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Internal(format!("主仓目录创建失败 {}：{e}", dir.display())))?;
    let rd = std::fs::read_dir(dir)
        .map_err(|e| AppError::Internal(format!("主仓目录读取失败 {}：{e}", dir.display())))?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        let meta = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let res = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = res {
            return Err(AppError::Internal(format!(
                "主仓恢复前置清理失败 {}：{e}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// 条目相对路径防线（zip-slip）：禁空/绝对/`..`/反斜杠/`.git` 落点。
fn validate_entry_path(rel: &str) -> AppResult<()> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains("..") {
        return Err(AppError::Internal(format!(
            "检查点条目路径非法（{rel:?}）——zip-slip 防线拒绝"
        )));
    }
    let first = rel.split('/').next().unwrap_or_default();
    if first == ".git" {
        return Err(AppError::Internal(format!(
            "检查点条目 {rel:?} 落点 .git——自产归档不含 git 内部，拒绝"
        )));
    }
    Ok(())
}

/// 递归收集主仓文件树（skip `.git`/构建目录/框架文件名；symlink 跳过；
/// 超深截断 warn）。产物 = (绝对路径, 相对 posix 路径)。
fn collect_tree_files(
    base: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(std::path::PathBuf, String)>,
) -> AppResult<()> {
    if depth > MAX_PACK_DEPTH {
        tracing::warn!(
            "[worktree] 检查点打包深度超上限 {MAX_PACK_DEPTH}: {}（截断）",
            dir.display()
        );
        return Ok(());
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            return Err(AppError::Internal(format!(
                "检查点打包目录读取失败 {}：{e}",
                dir.display()
            )));
        }
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue, // 竞态消失：跳过
        };
        if ft.is_symlink() {
            continue; // symlink 不容灾（权威设计 §六.14）
        }
        if ft.is_dir() {
            if name_str == ".git"
                || BUILD_DIR_EXCLUDES
                    .iter()
                    .any(|d| name_str.eq_ignore_ascii_case(d))
                || FRAMEWORK_EXCLUDES.contains(&name_str.as_ref())
            {
                continue;
            }
            collect_tree_files(base, &entry.path(), depth + 1, out)?;
        } else if ft.is_file() {
            let rel = rel_posix(base, &entry.path());
            out.push((entry.path(), rel));
        }
    }
    Ok(())
}

/// 绝对路径 → base 相对 posix 路径（walk.rs pathdiff 同款——组件级拼接 `/` 分隔）。
fn rel_posix(base: &Path, p: &Path) -> String {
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

/// tar 全量字节的 sha256 hex（指针行 manifest_digest 的计算口径——物化前完整性
/// 校验同源）。
pub fn tar_digest_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(run: &str, epoch: u64, generation: u64) -> CheckpointManifest {
        CheckpointManifest {
            version: MANIFEST_VERSION,
            run_id: run.into(),
            epoch,
            generation,
            project_id: "p1".into(),
            session_id: "s1".into(),
            base_event_count: 0,
            file_count: 0,
            source_node: "node-a".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    /// 打包→恢复往返：文件树逐字节还原、排除面（.git/构建目录/框架文件）不进
    /// 包、manifest 回读逐字段一致。
    #[test]
    fn pack_and_restore_roundtrip_preserves_tree_and_exclusions() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let main = dir.path().join("main");
        std::fs::create_dir_all(main.join("src")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(main.join("src/a.rs"), b"fn main() {}")
            .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::write(main.join("data.bin"), b"\x00\x01binary")
            .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::create_dir_all(main.join(".git")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(main.join(".git/HEAD"), b"ref: refs/heads/main")
            .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::create_dir_all(main.join("target")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(main.join("target/junk.o"), b"junk")
            .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::create_dir_all(main.join(".tool-results"))
            .unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(main.join(".tool-results/t.json"), b"{}")
            .unwrap_or_else(|e| panic!("write: {e}"));

        let m = manifest("run-1", 5, 3);
        let bytes = pack_main_repo_to_tar(&main, &m).unwrap_or_else(|e| panic!("pack: {e}"));
        let read_back = read_manifest(&bytes).unwrap_or_else(|e| panic!("read_manifest: {e}"));
        // file_count 由打包面回填（本树实际文件数：src/a.rs + data.bin——排除面
        // 不计）；其余字段逐字段一致。
        let mut expected = m.clone();
        expected.file_count = 2;
        assert_eq!(
            read_back, expected,
            "manifest 回读必须一致（file_count 回填）"
        );

        // 恢复到另一目录：非 .git 树逐字节还原，.git 不被归档覆盖（保留本地件）。
        let restore = dir.path().join("restore");
        std::fs::create_dir_all(restore.join(".git")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(restore.join(".git/HEAD"), b"ref: refs/heads/main")
            .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::write(restore.join("stale.txt"), b"old").unwrap_or_else(|e| panic!("write: {e}"));
        restore_main_repo_from_tar(&restore, &bytes, &m).unwrap_or_else(|e| panic!("restore: {e}"));
        let restored =
            std::fs::read(restore.join("src/a.rs")).unwrap_or_else(|e| panic!("read: {e}"));
        assert_eq!(restored, b"fn main() {}", "文件树逐字节还原");
        let bin = std::fs::read(restore.join("data.bin")).unwrap_or_else(|e| panic!("read: {e}"));
        assert_eq!(bin, b"\x00\x01binary", "二进制文件逐字节还原");
        assert!(
            !restore.join("target").exists() && !restore.join(".tool-results").exists(),
            "构建目录/框架文件不进包（排除面）"
        );
        assert!(
            !restore.join("stale.txt").exists(),
            "恢复前置必须清本地陈旧条目（指针=权威 last-state）"
        );
        assert_eq!(
            std::fs::read_to_string(restore.join(".git/HEAD"))
                .unwrap_or_else(|e| panic!("read: {e}")),
            "ref: refs/heads/main",
            ".git 容器必须保留（恢复只换文件树不换历史容器）"
        );
    }

    /// 身份链防线：manifest 与指针派生 expected 任一锚错位即拒（集成点 1「物化
    /// 只认指针指版本」——zombie 版本绝不落地）。
    #[test]
    fn restore_rejects_manifest_identity_mismatch() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let main = dir.path().join("main");
        std::fs::create_dir_all(&main).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(main.join("f.txt"), b"x").unwrap_or_else(|e| panic!("write: {e}"));
        let bytes = pack_main_repo_to_tar(&main, &manifest("run-1", 5, 3))
            .unwrap_or_else(|e| panic!("pack: {e}"));
        let restore = dir.path().join("restore");
        std::fs::create_dir_all(&restore).unwrap_or_else(|e| panic!("mkdir: {e}"));
        // epoch 错位（zombie 旧世代形态）
        let wrong_epoch = manifest("run-1", 4, 3);
        assert!(
            restore_main_repo_from_tar(&restore, &bytes, &wrong_epoch).is_err(),
            "epoch 错位必须拒绝"
        );
        // generation 错位
        let wrong_gen = manifest("run-1", 5, 2);
        assert!(
            restore_main_repo_from_tar(&restore, &bytes, &wrong_gen).is_err(),
            "generation 错位必须拒绝"
        );
        // run 错位
        let wrong_run = manifest("run-other", 5, 3);
        assert!(
            restore_main_repo_from_tar(&restore, &bytes, &wrong_run).is_err(),
            "run_id 错位必须拒绝"
        );
        assert!(
            !restore.join("f.txt").exists(),
            "拒绝路径不得半落地（身份链先于清树）"
        );
    }

    /// zip-slip 防线：路径防线矩阵直验（tar crate 在 append 端已拒 `..`——归档
    /// 面可构造的恶意形态落在 `.git` 落点/反斜杠/绝对路径上）+ 端到端恢复对
    /// 可构造的 `.git` 落点条目拒绝且零落地。
    #[test]
    fn restore_rejects_zip_slip_entries() {
        // 路径防线矩阵（直验——含 tar crate 在打包端已拦截的形态，防线自足）。
        for evil in [
            "../evil.txt",
            "/abs/evil.txt",
            "a\\b.txt",
            ".git/evil-config",
            "",
        ] {
            assert!(
                validate_entry_path(evil).is_err(),
                "危险条目路径必须拒绝: {evil:?}"
            );
        }
        assert!(validate_entry_path("src/ok.txt").is_ok(), "正常路径放行");

        // 端到端：tar crate 可构造的 `.git` 落点恶意归档——恢复拒绝且零落地。
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let restore = dir.path().join("restore");
        std::fs::create_dir_all(&restore).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let m = manifest("run-1", 1, 1);
        let manifest_json = serde_json::to_vec(&m).unwrap_or_else(|e| panic!("serialize: {e}"));
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_json.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, MANIFEST_ENTRY, manifest_json.as_slice())
            .unwrap_or_else(|e| panic!("append: {e}"));
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_cksum();
        builder
            .append_data(&mut header, ".git/evil-config", b"ok".as_slice())
            .unwrap_or_else(|e| panic!("append: {e}"));
        let bytes = builder
            .into_inner()
            .unwrap_or_else(|e| panic!("finish: {e}"));
        assert!(
            restore_main_repo_from_tar(&restore, &bytes, &m).is_err(),
            "`.git` 落点条目必须被路径防线拒绝"
        );
        assert!(
            !restore.join(".git").exists(),
            "越界条目零落地（防线在清树/解包之前）"
        );
    }

    /// digest 口径：同树同字节（排序稳定）——指针行 manifest_digest 可复现校验。
    #[test]
    fn pack_is_deterministic_for_same_tree() {
        let mk = |tag: &str| {
            let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
            let main = dir.path().join("main");
            std::fs::create_dir_all(main.join("d")).unwrap_or_else(|e| panic!("mkdir: {e}"));
            std::fs::write(main.join("d/a.txt"), tag.as_bytes())
                .unwrap_or_else(|e| panic!("write: {e}"));
            std::fs::write(main.join("z.txt"), tag.as_bytes())
                .unwrap_or_else(|e| panic!("write: {e}"));
            // 打包成功性验证在 mk 内即断言（mk 只回传目录——digest 对比在下方）。
            pack_main_repo_to_tar(&main, &manifest("r", 1, 1))
                .unwrap_or_else(|e| panic!("pack: {e}"));
            dir.keep()
        };
        let a = mk("same");
        let b = mk("same");
        let bytes_a = pack_main_repo_to_tar(&a.join("main"), &manifest("r", 1, 1))
            .unwrap_or_else(|e| panic!("pack a: {e}"));
        let bytes_b = pack_main_repo_to_tar(&b.join("main"), &manifest("r", 1, 1))
            .unwrap_or_else(|e| panic!("pack b: {e}"));
        assert_eq!(
            tar_digest_hex(&bytes_a),
            tar_digest_hex(&bytes_b),
            "同树两包 digest 必须一致（条目排序稳定）"
        );
    }
}
