//! 同文件写锁：write_file/edit_file 对同一路径互斥（跨工具实例共享）。
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

pub struct FileLocks {
    map: DashMap<PathBuf, Arc<AsyncMutex<()>>>,
}

impl Default for FileLocks {
    fn default() -> Self {
        Self::new()
    }
}

impl FileLocks {
    pub fn new() -> Self {
        Self {
            map: DashMap::new(),
        }
    }

    /// 规范化路径后取锁（同一路径串与指向同一文件的不同写法互斥）。
    pub async fn lock(&self, path: &Path) -> OwnedMutexGuard<()> {
        let key = normalize(path);
        let entry = self
            .map
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone();
        entry.lock_owned().await
    }
}

fn normalize(path: &Path) -> PathBuf {
    // 尽力规范化；失败则词法归一：清洗 `.` 组件（`./a.txt` 与 `a.txt` 同键），
    // Windows 下统一小写（路径大小写不敏感，`A.txt` 与 `a.txt` 同键）。
    let normalized = path
        .canonicalize()
        .unwrap_or_else(|_| lexical_normalize(path));
    fold_case(normalized)
}

/// 词法归一：逐组件拷贝，跳过 `.`（CurDir）组件。
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        if matches!(comp, Component::CurDir) {
            continue;
        }
        out.push(comp);
    }
    out
}

#[cfg(windows)]
fn fold_case(p: PathBuf) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

#[cfg(not(windows))]
fn fold_case(p: PathBuf) -> PathBuf {
    p
}
