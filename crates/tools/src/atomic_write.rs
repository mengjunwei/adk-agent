//! 同目录唯一临时文件 + rename 的原子落盘（防半写文件、防并发写者互踩临时文件）。
//!
//! 平台与 Windows 语义说明：
//! - 临时文件用 `create_new(true)` 原子排他创建，名字为 `.{原名}.{随机16hex}.adktmp`
//!   （uuid v7 尾部随机位——v7 前 12 位是毫秒时间戳，并发同毫秒会撞，故取尾段；
//!   再用 `create_new` 由 OS 保证绝不覆盖任何在途临时文件）。
//! - `std::fs::rename` 在 Windows 映射 `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`，
//!   NTFS/ReFS 上对已存在常规目标文件是原子替换；Rust std 在 Windows 默认给文件句柄
//!   带 `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE` 共享模式，故目标被
//!   本进程或其他同口径句柄打开（读）时仍可被替换（共享删除语义）。杀毒/索引器瞬时
//!   占用导致的 `ERROR_SHARING_VIOLATION`/`ACCESS_DENIED` 经有限退避重试吸收。
//! - 全程先写临时文件 → flush → sync_all → 关闭句柄 → rename；任一步失败或 panic
//!   展开时 guard Drop 删除临时文件，绝不在目标目录留半截 `.adktmp` 残文件。

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;

/// 临时文件扩展名（供落盘保留上限清理时识别并跳过在途临时文件）。
pub const TMP_EXT: &str = "adktmp";

pub fn is_tmp_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == TMP_EXT)
}

/// 随机 16 hex 段（取 uuid v7 simple 的 [16..32] 随机位段）。
fn rand_hex() -> String {
    uuid::Uuid::now_v7()
        .simple()
        .to_string()
        .chars()
        .skip(16)
        .take(16)
        .collect()
}

/// 同目录唯一临时路径：`dir/.{target_name}.{rand}.adktmp`。
pub fn unique_tmp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let dir = target.parent().unwrap_or_else(|| Path::new(""));
    dir.join(format!(".{name}.{}.{}", rand_hex(), TMP_EXT))
}

struct TmpGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn rename_replace_sync(tmp: &Path, target: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0u64..8 {
        match std::fs::rename(tmp, target) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                // Windows 外部进程短瞬锁占用退避重试；非 Windows 亦无害（正常一次成功）
                std::thread::sleep(Duration::from_millis(10 * (attempt + 1)));
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("atomic rename failed")))
}

/// 同步原子写（供持锁同步落盘路径 `write_file`/`edit_file` 使用；调用前父目录须已存在，
/// 也可由本函数内 `create_dir_all` 兜底创建——这里统一 `create_dir_all(parent)`）。
pub fn atomic_write(target: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    for _ in 0..16 {
        let tmp = unique_tmp_path(target);
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp);
        let mut file = match opened {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let mut guard = TmpGuard {
            path: tmp.clone(),
            committed: false,
        };
        file.write_all(content)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        rename_replace_sync(&tmp, target)?;
        guard.committed = true;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "无法分配唯一临时文件（16 次冲突）",
    ))
}

struct AsyncTmpGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for AsyncTmpGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

async fn rename_replace_async(tmp: &Path, target: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0u64..8 {
        match tokio::fs::rename(tmp, target).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(10 * (attempt + 1))).await;
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("atomic rename failed")))
}

/// 异步原子写（`tokio::fs`；语义同 [`atomic_write`]）。
pub async fn atomic_write_async(target: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    for _ in 0..16 {
        let tmp = unique_tmp_path(target);
        let opened = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await;
        let mut file = match opened {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let mut guard = AsyncTmpGuard {
            path: tmp.clone(),
            committed: false,
        };
        file.write_all(content).await?;
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        rename_replace_async(&tmp, target).await?;
        guard.committed = true;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "无法分配唯一临时文件（16 次冲突）",
    ))
}
