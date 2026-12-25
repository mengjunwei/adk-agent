//! 压缩包安全解压与原子目录换入共享层（技能/插件上传安装共用）。
//!
//! 硬边界（不可绕过）：
//! ① 格式只认 magic bytes：ZIP（`PK\x03\x04`）与 gzip（`1f 8b`）两种；明确拒绝
//!    `.tar.xz`/xz 魔数与裸 tar（`ustar` 偏移头）——杜绝把 `.tar.xz` 喂给裸 tar 的坑。
//! ② 大小与数量三道闸：压缩包字节上限（默认 50 MiB）+ 解压后累计真实写出字节上限
//!    （默认 200 MiB，流式 `.take()` 边写边计，防伪造 zip 头解压炸弹）+ 文件条目数上限。
//! ③ 路径条目白名单：拒绝绝对路径、`..` 段、盘符/ADS 冒号、NUL、Windows 保留设备名；
//!    `\` 统一归一为 `/` 后按段构造相对路径（跨平台拒绝 `..\evil`）。
//! ④ 链接与特殊文件拒绝：tar 仅收 Regular/Directory（拒 symlink/hardlink/设备/FIFO），
//!    zip 查 unix mode S_IFLNK 与非普通/目录文件类型；每条落盘前对父目录 canonicalize
//!    并验证仍在本次独占暂存目录 canonical root 内，落盘后再复核文件 canonical path。
//! ⑤ 目标目录先 `create_dir_all` 再解包（cortex 3d2bff1 教训），解包器一律手工写普通
//!    文件而非调用 crate 自带 unpack（杜绝其隐式 symlink/权限行为）。

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use util::{AppError, AppResult, ErrorCode};

pub const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;
pub const DEFAULT_MAX_UNPACKED_BYTES: u64 = 200 * 1024 * 1024;
pub const DEFAULT_MAX_ARCHIVE_FILES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_archive_bytes: u64,
    pub max_unpacked_bytes: u64,
    pub max_files: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
            max_unpacked_bytes: DEFAULT_MAX_UNPACKED_BYTES,
            max_files: DEFAULT_MAX_ARCHIVE_FILES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

impl ArchiveFormat {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
        }
    }
}

fn unsafe_err(msg: impl Into<String>) -> AppError {
    AppError::Org(ErrorCode::ARCHIVE_UNSAFE, msg.into())
}

fn too_large_err(msg: impl Into<String>) -> AppError {
    AppError::Org(ErrorCode::ARCHIVE_TOO_LARGE, msg.into())
}

pub fn invalid_err(msg: impl Into<String>) -> AppError {
    AppError::Org(ErrorCode::ARCHIVE_INVALID, msg.into())
}

pub fn conflict_err(msg: impl Into<String>) -> AppError {
    AppError::Org(ErrorCode::ARCHIVE_CONFLICT, msg.into())
}

fn io_internal(ctx: &str, e: io::Error) -> AppError {
    AppError::Internal(format!("{ctx}：{e}"))
}

/// 按魔数识别压缩格式；`.tar.xz` / `.txz` / xz 魔数 / 裸 tar 一律显式拒绝。
pub fn detect_format(bytes: &[u8], filename: Option<&str>) -> AppResult<ArchiveFormat> {
    if let Some(name) = filename {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".tar.xz") || lower.ends_with(".txz") || lower.ends_with(".xz") {
            return Err(unsafe_err(
                "不支持 .tar.xz 压缩包，请改用 .zip 或 .tar.gz/.tgz 格式",
            ));
        }
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(ArchiveFormat::TarGz);
    }
    if bytes.starts_with(&[0x50, 0x4b, 0x03, 0x04]) || bytes.starts_with(&[0x50, 0x4b, 0x05, 0x06])
    {
        return Ok(ArchiveFormat::Zip);
    }
    if bytes.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        return Err(unsafe_err(
            "不支持 .tar.xz 压缩包，请改用 .zip 或 .tar.gz/.tgz 格式",
        ));
    }
    if bytes.len() >= 262 && &bytes[257..262] == b"ustar" {
        return Err(unsafe_err(
            "不支持未压缩裸 tar 包，请改用 .tar.gz/.tgz 或 .zip 格式",
        ));
    }
    Err(unsafe_err(
        "无法识别的压缩包格式（文件内容与 .zip/.tar.gz 魔数不符），仅支持 .zip 或 .tar.gz/.tgz",
    ))
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let upper = seg
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['.', ' '])
        .to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0')
}

/// 校验并归一化条目相对路径：返回 `None` 表示根目录自身条目（`.`/`./`）可跳过。
pub fn safe_relative_path(raw: &str) -> AppResult<Option<PathBuf>> {
    if raw.contains('\0') {
        return Err(unsafe_err("压缩包含含 NUL 字节的不安全条目名"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(unsafe_err(format!(
            "压缩包包含绝对路径条目，拒绝解压：{raw}"
        )));
    }
    let normalized = raw.replace('\\', "/");
    let mut rel = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(unsafe_err(format!(
                "压缩包包含路径穿越（..）条目，拒绝解压：{raw}"
            )));
        }
        if seg.contains(':') {
            return Err(unsafe_err(format!(
                "压缩包包含盘符或流路径条目，拒绝解压：{raw}"
            )));
        }
        if is_windows_reserved_name(seg) {
            return Err(unsafe_err(format!(
                "压缩包包含系统保留名称条目，拒绝解压：{raw}"
            )));
        }
        rel.push(seg);
    }
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    // 双保险：构造出的 PathBuf 只能含 Normal 段（绝无 RootDir/ParentDir/Prefix）
    for c in rel.components() {
        if !matches!(c, Component::Normal(_)) {
            return Err(unsafe_err(format!(
                "压缩包包含非法路径分量，拒绝解压：{raw}"
            )));
        }
    }
    Ok(Some(rel))
}

fn ensure_within_root(canonical_root: &Path, target_parent: &Path) -> AppResult<PathBuf> {
    let canon = fs::canonicalize(target_parent).map_err(|e| io_internal("解析解压目录失败", e))?;
    if !canon.starts_with(canonical_root) {
        return Err(unsafe_err("解压目标路径逃出暂存根目录，已中止"));
    }
    Ok(canon)
}

struct ExtractBudget {
    limits: ArchiveLimits,
    total_bytes: u64,
    file_count: usize,
    canonical_root: PathBuf,
}

impl ExtractBudget {
    fn write_dir_entry(&mut self, dest_root: &Path, rel: &Path) -> AppResult<()> {
        let full = dest_root.join(rel);
        fs::create_dir_all(&full).map_err(|e| io_internal("创建解压子目录失败", e))?;
        self.check_parent(&full).map(|_| ())
    }

    fn check_parent(&self, path: &Path) -> AppResult<PathBuf> {
        let parent = path
            .parent()
            .ok_or_else(|| unsafe_err("解压条目缺少父目录"))?;
        ensure_within_root(&self.canonical_root, parent)
    }

    fn write_file_entry<R: Read>(
        &mut self,
        dest_root: &Path,
        rel: &Path,
        reader: &mut R,
    ) -> AppResult<()> {
        self.file_count += 1;
        if self.file_count > self.limits.max_files {
            return Err(too_large_err(format!(
                "压缩包内文件数量超过上限 {}（防解压炸弹）",
                self.limits.max_files
            )));
        }
        let full = dest_root.join(rel);
        // 先确保父目录存在（zip 常无显式目录条目，直接 canonicalize 会 NotFound），
        // 再 canonicalize 校验父目录确实在本次独占暂存根内
        if let Some(pdir) = full.parent() {
            fs::create_dir_all(pdir).map_err(|e| io_internal("创建解压父目录失败", e))?;
        }
        if let Ok(md) = fs::symlink_metadata(&full)
            && md.file_type().is_symlink()
        {
            return Err(unsafe_err("解压目标已存在符号链接，拒绝覆盖"));
        }
        let parent = self.check_parent(&full)?;
        let target = parent.join(
            rel.file_name()
                .ok_or_else(|| unsafe_err("解压文件名无效"))?,
        );
        let mut out = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)
            .map_err(|e| io_internal("创建解压文件失败", e))?;
        let remaining = self
            .limits
            .max_unpacked_bytes
            .saturating_sub(self.total_bytes);
        let mut bounded = reader.take(remaining.saturating_add(1));
        let written =
            io::copy(&mut bounded, &mut out).map_err(|e| io_internal("写出解压文件失败", e))?;
        out.flush()
            .map_err(|e| io_internal("刷新解压文件失败", e))?;
        drop(out);
        self.total_bytes = self.total_bytes.saturating_add(written);
        if self.total_bytes > self.limits.max_unpacked_bytes {
            return Err(too_large_err(format!(
                "解压后总大小超过上限 {} MiB（防 zip bomb）",
                self.limits.max_unpacked_bytes / (1024 * 1024)
            )));
        }
        ensure_within_root(&self.canonical_root, &target)?;
        Ok(())
    }
}

/// 安全解压 zip / tar.gz 字节到 `dest_dir`（先建目录再逐条校验解包）。
pub fn extract_archive(
    bytes: &[u8],
    filename: Option<&str>,
    dest_dir: &Path,
    limits: &ArchiveLimits,
) -> AppResult<ArchiveFormat> {
    if bytes.len() as u64 > limits.max_archive_bytes {
        return Err(too_large_err(format!(
            "压缩包大小 {} 字节超过上限 {} MiB（max_archive_bytes）",
            bytes.len(),
            limits.max_archive_bytes / (1024 * 1024)
        )));
    }
    let format = detect_format(bytes, filename)?;
    fs::create_dir_all(dest_dir).map_err(|e| io_internal("创建解压目标目录失败", e))?;
    let canonical_root =
        fs::canonicalize(dest_dir).map_err(|e| io_internal("解析解压目标目录失败", e))?;
    let mut budget = ExtractBudget {
        limits: *limits,
        total_bytes: 0,
        file_count: 0,
        canonical_root,
    };
    match format {
        ArchiveFormat::TarGz => extract_tar_gz(bytes, dest_dir, &mut budget)?,
        ArchiveFormat::Zip => extract_zip(bytes, dest_dir, &mut budget)?,
    }
    Ok(format)
}

fn extract_tar_gz(bytes: &[u8], dest_root: &Path, budget: &mut ExtractBudget) -> AppResult<()> {
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| unsafe_err(format!("读取 tar 目录失败（非有效 tar.gz）：{e}")))?;
    for item in entries {
        let mut entry = item.map_err(|e| unsafe_err(format!("读取 tar 条目失败：{e}")))?;
        let path = entry
            .path()
            .map_err(|e| unsafe_err(format!("解析 tar 条目路径失败：{e}")))?;
        let raw = path
            .to_str()
            .ok_or_else(|| unsafe_err("tar 包含非 UTF-8 路径条目"))?
            .to_string();
        let Some(rel) = safe_relative_path(&raw)? else {
            continue;
        };
        let et = entry.header().entry_type();
        if et.is_pax_global_extensions() {
            continue;
        }
        if et.is_symlink() || et.is_hard_link() {
            return Err(unsafe_err(format!(
                "压缩包包含符号链接或硬链接条目，拒绝解压：{raw}"
            )));
        }
        if et.is_dir() {
            budget.write_dir_entry(dest_root, &rel)?;
        } else if et.is_file() {
            budget.write_file_entry(dest_root, &rel, &mut entry)?;
        } else {
            return Err(unsafe_err(format!(
                "压缩包包含非普通文件/目录类型条目，拒绝解压：{raw}"
            )));
        }
    }
    Ok(())
}

fn extract_zip(bytes: &[u8], dest_root: &Path, budget: &mut ExtractBudget) -> AppResult<()> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes))
        .map_err(|e| unsafe_err(format!("读取 zip 文件失败：{e}")))?;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| unsafe_err(format!("读取 zip 条目 {i} 失败：{e}")))?;
        let name = file.name().to_string();
        let mode = file.unix_mode().unwrap_or(0);
        let ftype = mode & 0o170000;
        if ftype == 0o120000 {
            return Err(unsafe_err(format!(
                "zip 包含符号链接条目，拒绝解压：{name}"
            )));
        }
        let is_dir = file.is_dir() || name.ends_with('/');
        if mode != 0 && ftype != 0o100000 && ftype != 0o040000 {
            return Err(unsafe_err(format!(
                "zip 包含特殊文件类型条目，拒绝解压：{name}"
            )));
        }
        let Some(rel) = safe_relative_path(&name)? else {
            continue;
        };
        if is_dir {
            budget.write_dir_entry(dest_root, &rel)?;
        } else {
            budget.write_file_entry(dest_root, &rel, &mut file)?;
        }
    }
    Ok(())
}

/// 递归复制普通目录树（拒绝源内符号链接，防意外跟随外链）。
pub fn copy_dir_all(src: &Path, dest: &Path) -> AppResult<()> {
    fs::create_dir_all(dest).map_err(|e| io_internal("创建目标目录失败", e))?;
    let entries = fs::read_dir(src).map_err(|e| io_internal("读取源目录失败", e))?;
    for item in entries {
        let entry = item.map_err(|e| io_internal("遍历源目录失败", e))?;
        let ft = entry
            .file_type()
            .map_err(|e| io_internal("读取文件类型失败", e))?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if ft.is_symlink() {
            return Err(unsafe_err("目录树中包含符号链接，拒绝复制"));
        }
        if ft.is_dir() {
            copy_dir_all(&from, &to)?;
        } else if ft.is_file() {
            fs::copy(&from, &to).map_err(|e| io_internal("复制文件失败", e))?;
        }
    }
    Ok(())
}

fn nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 已备好临时副本的原子目录换入令牌：先 `.tmp-` 落齐，commit 时旧目录挪 `.old-` 备份、
/// 新目录 rename 就位；rename 失败自动把 `.old-` 改回原名。Drop 兜底清理未提交的 `.tmp-`。
pub struct StagedDir {
    tmp_path: PathBuf,
    dest_path: PathBuf,
    committed: bool,
}

pub fn stage_dir(src_dir: &Path, dest_path: &Path) -> AppResult<StagedDir> {
    let parent = dest_path
        .parent()
        .ok_or_else(|| io_internal("目标目录无父路径", io::Error::other("no parent")))?;
    fs::create_dir_all(parent).map_err(|e| io_internal("创建目标父目录失败", e))?;
    let key = dest_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "dir".into());
    let tmp_path = parent.join(format!(".tmp-{key}-{}", nonce()));
    copy_dir_all(src_dir, &tmp_path).inspect_err(|_e| {
        let _ = fs::remove_dir_all(&tmp_path);
    })?;
    Ok(StagedDir {
        tmp_path,
        dest_path: dest_path.to_path_buf(),
        committed: false,
    })
}

impl StagedDir {
    pub fn commit(mut self) -> AppResult<()> {
        if self.dest_path.exists() {
            let parent = self
                .dest_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let key = self
                .dest_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "dir".into());
            let old_path = parent.join(format!(".old-{key}-{}", nonce()));
            fs::rename(&self.dest_path, &old_path).map_err(|e| io_internal("备份旧目录失败", e))?;
            if let Err(e) = fs::rename(&self.tmp_path, &self.dest_path) {
                let _ = fs::rename(&old_path, &self.dest_path);
                let _ = fs::remove_dir_all(&self.tmp_path);
                return Err(io_internal("原子换入新目录失败", e));
            }
            let _ = fs::remove_dir_all(&old_path);
        } else if let Err(e) = fs::rename(&self.tmp_path, &self.dest_path) {
            return Err(io_internal("原子落位目录失败", e));
        }
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        if !self.committed && self.tmp_path.exists() {
            let _ = fs::remove_dir_all(&self.tmp_path);
        }
    }
}

/// 静默递归删目录（不存在视为已达成）。
pub fn remove_dir_quiet(path: &Path) {
    match fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(path = %path.display(), error = %e, "目录清理失败"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(io::Cursor::new(&mut buf));
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                if name.ends_with('/') {
                    w.add_directory(*name, opts)
                        .unwrap_or_else(|e| panic!("zip add dir: {e}"));
                } else {
                    w.start_file(*name, opts)
                        .unwrap_or_else(|e| panic!("zip start file: {e}"));
                    w.write_all(data)
                        .unwrap_or_else(|e| panic!("zip write: {e}"));
                }
            }
            w.finish().unwrap_or_else(|e| panic!("zip finish: {e}"));
        }
        buf
    }

    fn make_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let enc = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
            let mut b = tar::Builder::new(enc);
            for (name, data) in entries {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, *name, *data)
                    .unwrap_or_else(|e| panic!("tar append: {e}"));
            }
            b.finish().unwrap_or_else(|e| panic!("tar finish: {e}"));
        }
        out
    }

    fn make_raw_tar_gz(name: &str, type_flag: u8, link: Option<&str>) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        let mode = b"0000644\0";
        header[100..100 + mode.len()].copy_from_slice(mode);
        header[124..124 + 12].copy_from_slice(b"00000000000\0");
        header[136..136 + 12].copy_from_slice(b"00000000000\0");
        if let Some(l) = link {
            header[157..157 + l.len()].copy_from_slice(l.as_bytes());
        }
        header[148..156].fill(b' ');
        header[156] = type_flag;
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        let cksum = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(cksum.as_bytes());
        let mut raw = Vec::new();
        raw.extend_from_slice(&header);
        // symlink size=0；文件条目 size=1
        if type_flag == b'0' {
            raw.push(b'x');
            raw.resize(1024, 0);
        } else {
            raw.resize(1024, 0);
        }
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            enc.write_all(&raw)
                .unwrap_or_else(|e| panic!("gz write: {e}"));
            enc.finish().unwrap_or_else(|e| panic!("gz finish: {e}"));
        }
        gz
    }

    #[test]
    fn zip_and_tar_gz_extract_and_reject_format_spoof() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let z = make_zip(&[("pkg/SKILL.md", b"hello"), ("pkg/scripts/a.sh", b"echo ok")]);
        let root = dir.path().join("a");
        let fmt = extract_archive(&z, Some("x.zip"), &root, &ArchiveLimits::default())
            .unwrap_or_else(|e| panic!("zip extract: {e:?}"));
        assert_eq!(fmt, ArchiveFormat::Zip);
        assert_eq!(
            fs::read_to_string(root.join("pkg/scripts/a.sh")).unwrap_or_default(),
            "echo ok"
        );

        let t = make_tar_gz(&[("SKILL.md", b"hi"), ("references/ref.md", b"ref")]);
        let root2 = dir.path().join("b");
        let fmt2 = extract_archive(&t, Some("x.tar.gz"), &root2, &ArchiveLimits::default())
            .unwrap_or_else(|e| panic!("tar.gz extract: {e:?}"));
        assert_eq!(fmt2, ArchiveFormat::TarGz);

        // .tar.xz 文件名与 xz 魔数都拒绝；改扩展名伪装也按 magic 拒绝
        assert!(detect_format(&z, Some("x.tar.xz")).is_err());
        assert!(detect_format(&[0xfd, b'7', b'z', b'X', b'Z', 0x00, 0, 0], None).is_err());
        assert!(detect_format(&[1, 2, 3, 4], Some("evil.zip")).is_err());
        // 扩展名叫 .tar.gz 但内容实为 zip：按 magic 走 zip 成功识别（不盲信扩展名）
        assert_eq!(
            detect_format(&z, Some("spoof.tar.gz")).unwrap_or(ArchiveFormat::TarGz),
            ArchiveFormat::Zip
        );
    }

    #[test]
    fn zip_slip_and_abs_paths_and_size_limits_rejected() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        for bad in [
            "../evil.md",
            "a/../../evil.md",
            "/abs/evil.md",
            "..\\win.md",
            "C:/drive.md",
        ] {
            let z = make_zip(&[(bad, b"x")]);
            let dest = dir.path().join("case");
            let r = extract_archive(&z, Some("x.zip"), &dest, &ArchiveLimits::default());
            assert!(r.is_err(), "应拒绝危险条目 {bad}");
            assert!(!dir.path().join("evil.md").exists());
        }
        // tar 中 ../evil.md 用原始 header 字节构造（tar crate set_path 自身已拦 ..，真实攻击者直接写裸字节）
        let t = make_raw_tar_gz("../evil.md", b'0', None);
        let r_t = extract_archive(
            &t,
            Some("x.tar.gz"),
            &dir.path().join("t"),
            &ArchiveLimits::default(),
        );
        assert!(matches!(r_t, Err(AppError::Org(code, _)) if code == ErrorCode::ARCHIVE_UNSAFE));
        assert!(!dir.path().join("evil.md").exists());
        // tar symlink 条目拒绝
        let ts = make_raw_tar_gz("link.sh", b'2', Some("SKILL.md"));
        assert!(matches!(
            extract_archive(&ts, Some("s.tar.gz"), &dir.path().join("ts"), &ArchiveLimits::default()),
            Err(AppError::Org(code, _)) if code == ErrorCode::ARCHIVE_UNSAFE
        ));
        // zip symlink（unix mode S_IFLNK）条目拒绝
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            w.add_symlink("evil-link", "SKILL.md", opts)
                .unwrap_or_else(|e| panic!("zip symlink: {e}"));
            w.finish().unwrap_or_else(|e| panic!("zip finish: {e}"));
        }
        assert!(matches!(
            extract_archive(&buf, Some("l.zip"), &dir.path().join("zl"), &ArchiveLimits::default()),
            Err(AppError::Org(code, _)) if code == ErrorCode::ARCHIVE_UNSAFE
        ));

        // 解压后总字节超限（防 zip bomb）
        let big = vec![b'a'; 4096];
        let z = make_zip(&[("SKILL.md", &big)]);
        let limits = ArchiveLimits {
            max_archive_bytes: 1024 * 1024,
            max_unpacked_bytes: 1024,
            max_files: 10,
        };
        let r = extract_archive(&z, Some("x.zip"), &dir.path().join("bomb"), &limits);
        assert!(matches!(r, Err(AppError::Org(code, _)) if code == ErrorCode::ARCHIVE_TOO_LARGE));

        // 包原始大小超限
        let limits2 = ArchiveLimits {
            max_archive_bytes: 10,
            max_unpacked_bytes: 1024 * 1024,
            max_files: 10,
        };
        let r2 = extract_archive(&z, Some("x.zip"), &dir.path().join("raw"), &limits2);
        assert!(matches!(r2, Err(AppError::Org(code, _)) if code == ErrorCode::ARCHIVE_TOO_LARGE));
    }

    #[test]
    fn staged_dir_swap_replaces_and_cleans_old_files() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let src1 = dir.path().join("src1");
        fs::create_dir_all(&src1).unwrap_or_else(|e| panic!("mkdir: {e}"));
        fs::write(src1.join("old-only.txt"), b"1").unwrap_or_else(|e| panic!("write: {e}"));
        let dest = dir.path().join("dest");
        let st = stage_dir(&src1, &dest).unwrap_or_else(|e| panic!("stage1: {e:?}"));
        st.commit().unwrap_or_else(|e| panic!("commit1: {e:?}"));

        let src2 = dir.path().join("src2");
        fs::create_dir_all(&src2).unwrap_or_else(|e| panic!("mkdir2: {e}"));
        fs::write(src2.join("new.txt"), b"2").unwrap_or_else(|e| panic!("write2: {e}"));
        let st2 = stage_dir(&src2, &dest).unwrap_or_else(|e| panic!("stage2: {e:?}"));
        // commit 前目标仍是旧版（未提交前不污染目标）
        assert!(dest.join("old-only.txt").exists());
        st2.commit().unwrap_or_else(|e| panic!("commit2: {e:?}"));
        assert!(dest.join("new.txt").exists());
        assert!(!dest.join("old-only.txt").exists());
    }
}
