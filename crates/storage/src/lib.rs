//! object_store 封装：local / s3 按 feature 装配、key 规范、两阶段 GC 水位线
//! （设计 §1.2 storage 条目、§3.4 大块写入崩溃一致性）。
//! local 后端必须 with_fsync(true)——object_store 默认关 fsync，Windows 目录项
//! fsync 为 no-op 存在掉电残余风险，读路径 digest 校验兜底（transcript 负责）。
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use bytes::Bytes;
use object_store::ObjectStore;
use object_store::ObjectStoreExt as _;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use tokio_stream::StreamExt as _;
use util::{AppError, AppResult};

/// 句柄可克隆（inner 为 Arc<dyn ObjectStore>）：归档等路径需把存储句柄复制给
/// TranscriptStore 等协作者（audit 域 archive_session_events 先例）。
#[derive(Clone)]
pub struct ObjectStorage {
    inner: Arc<dyn ObjectStore>,
}

impl ObjectStorage {
    /// 按 cfg.backend 装配后端。local：endpoint 为根目录（空则临时目录）；
    /// s3：endpoint+bucket（feature 门控，未编译报错——profile × 编译期校验的
    /// storage 段已在 config::validate 保守放行，此处兜底）。
    pub fn new(cfg: &config::StorageSection) -> AppResult<Self> {
        let inner: Arc<dyn ObjectStore> = match cfg.backend.as_str() {
            "local" => {
                let root = if cfg.endpoint.is_empty() {
                    std::env::temp_dir().join("adk-objects")
                } else {
                    PathBuf::from(&cfg.endpoint)
                };
                std::fs::create_dir_all(&root)
                    .map_err(|e| AppError::ObjectStore(format!("存储根目录创建失败：{e}")))?;
                let fs = LocalFileSystem::new_with_prefix(&root)
                    .map_err(|e| AppError::ObjectStore(format!("local 后端构造失败：{e}")))?
                    .with_fsync(true);
                Arc::new(fs)
            }
            #[cfg(feature = "s3")]
            "s3" => {
                let store = object_store::aws::AmazonS3Builder::new()
                    .with_endpoint(&cfg.endpoint)
                    .with_bucket_name(&cfg.bucket)
                    .with_allow_http(true) // RustFS/MinIO 内网 POC 常见 http；生产走 https
                    .build()
                    .map_err(|e| AppError::ObjectStore(format!("S3 后端构造失败：{e}")))?;
                Arc::new(store)
            }
            #[cfg(not(feature = "s3"))]
            "s3" => {
                return Err(AppError::Invalid("存储后端 s3 未编译入本二进制".into()));
            }
            other => {
                return Err(AppError::Invalid(format!("未知存储后端：{other}")));
            }
        };
        Ok(Self { inner })
    }

    /// 写入对象（临时文件 + rename 原子写由 object_store 保证；fsync 由构造开启）。
    pub async fn put(&self, key: &str, data: &[u8]) -> AppResult<()> {
        let key = normalize_key(key)?;
        self.inner
            .put(
                &Path::from(key.as_str()),
                Bytes::copy_from_slice(data).into(),
            )
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象写入失败 {key}：{e}")))?;
        Ok(())
    }

    /// 读取对象全量字节（事件/附件读路径；大对象流式消费由 artifact 域直接用
    /// inner 之前需评估——V1 附件 ≤20MB 全量读可接受）。
    pub async fn get(&self, key: &str) -> AppResult<Bytes> {
        let key = normalize_key(key)?;
        let result = self
            .inner
            .get(&Path::from(key.as_str()))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象读取失败 {key}：{e}")))?;
        result
            .bytes()
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象字节拉取失败 {key}：{e}")))
    }

    /// 删除对象。
    pub async fn delete(&self, key: &str) -> AppResult<()> {
        let key = normalize_key(key)?;
        self.inner
            .delete(&Path::from(key.as_str()))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象删除失败 {key}：{e}")))?;
        Ok(())
    }

    /// 对象存在性探测（HEAD）。
    pub async fn exists(&self, key: &str) -> AppResult<bool> {
        let key = normalize_key(key)?;
        Ok(self.inner.head(&Path::from(key.as_str())).await.is_ok())
    }

    /// GC 阶段一（设计 §3.4 两阶段水位线）：列出 last_modified 早于安全窗的
    /// 全部对象 key。**引用过滤不在本层**（DB 引用归调用方）：调用方对照
    /// session_events.content_ref / attachments.object_key 过滤出真孤儿，
    /// 二次扫描确认后交 purge 物理删。默认安全窗 24h 由调用方传入。
    pub async fn scan_orphans(&self, safe_window: StdDuration) -> AppResult<Vec<String>> {
        let cutoff =
            chrono::Utc::now() - chrono::Duration::from_std(safe_window).unwrap_or_default();
        let mut out = Vec::new();
        let mut stream = self.inner.list(None);
        while let Some(item) = stream.next().await {
            match item {
                Ok(meta) => {
                    if meta.last_modified < cutoff {
                        out.push(meta.location.to_string());
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "GC 扫描列举失败，跳过本条");
                }
            }
        }
        Ok(out)
    }

    /// GC 阶段二：物理删除清单内对象，返回成功删除数。
    /// 调用方契约：keys 必须已经过"无 DB 引用 + 二次复查"确认。
    pub async fn purge(&self, keys: &[String]) -> AppResult<usize> {
        let mut deleted = 0usize;
        for k in keys {
            if self.inner.delete(&Path::from(k.as_str())).await.is_ok() {
                deleted += 1;
            } else {
                tracing::warn!(key = %k, "GC 物理删除失败（对象可能已不存在），跳过");
            }
        }
        Ok(deleted)
    }
}

/// key 规范（设计 §1.2 "key 规范"条目）：非空、≤512 字节、小写、正斜杠分层、
/// 禁路径穿越（..）、禁反斜杠与绝对路径。返回归一化 key。
pub fn normalize_key(key: &str) -> AppResult<String> {
    if key.is_empty() || key.len() > 512 {
        return Err(AppError::Invalid("对象 key 长度非法（空或超 512）".into()));
    }
    if key.starts_with('/') || key.contains("..") || key.contains('\\') {
        return Err(AppError::Invalid("对象 key 含非法路径片段".into()));
    }
    Ok(key.to_ascii_lowercase())
}

/// 会话事件大块的内容寻址 key（digest hex 寻址——同内容天然去重，且不依赖
/// DB 序号分配顺序，先落 blob 后开事务的崩溃窗口不产生悬空引用，设计 §3.4）。
pub fn event_key(session_id: uuid::Uuid, digest_hex: &str) -> String {
    format!("events/{session_id}/{digest_hex}.bin")
}

/// 入站附件 key。
pub fn attachment_key(tenant_id: uuid::Uuid, attachment_id: uuid::Uuid, ext: &str) -> String {
    format!("attachments/{tenant_id}/{attachment_id}.{ext}")
}
