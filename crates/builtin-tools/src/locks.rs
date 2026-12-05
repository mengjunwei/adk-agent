//! 同文件写锁：write_file/edit_file 对同一路径互斥（跨工具实例共享）。
use std::path::{Path, PathBuf};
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
    // 尽力规范化；失败则用原样（不同表示的同一文件退化为不互斥，安全方向见偏差登记）
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
