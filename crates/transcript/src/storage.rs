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

/// [`ObjectStorage::get_bounded`] 结果（B-3 评审 O1）：超限=HEAD 元信息预检即拒
/// （零整读）；放行=整读 `Bytes`（零 `Vec` 复制）。
#[derive(Debug)]
pub enum BoundedObject {
    /// 放行：对象字节（`bytes.len() <= max_bytes`）。
    Bytes(Bytes),
    /// 超限拒绝：对象字节数（来自 HEAD 元信息；或读后复核时来自实际字节数）。
    TooLarge(u64),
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
                let store = s3_builder(cfg)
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

    /// 有界读取（item 282 B-3 评审 O1）：先经对象存储 HEAD 元信息（`ObjectStoreExt::head`
    /// 走 `get_opts(head=true)`，只取元数据不拉取对象内容）预检 `max_bytes` 上限——
    /// 超限对象 `Ok(BoundedObject::TooLarge(size))` **不调用整读**（零字节拉取，峰值
    /// 内存与对象大小解耦）；放行后才整读并返回 `Bytes`（零 `Vec` 复制）。读后再复核
    /// 长度（防 HEAD 与 GET 之间对象被替换的竞态）：仍超限同样按 `TooLarge` 返回。
    /// 对象缺失/存储失败按 `AppError::ObjectStore` 透出（与 [`Self::get`] 同口径）。
    pub async fn get_bounded(&self, key: &str, max_bytes: usize) -> AppResult<BoundedObject> {
        let key = normalize_key(key)?;
        let meta = self
            .inner
            .head(&Path::from(key.as_str()))
            .await
            .map_err(|e| AppError::ObjectStore(format!("对象元信息读取失败 {key}：{e}")))?;
        let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if meta.size > limit {
            return Ok(BoundedObject::TooLarge(meta.size));
        }
        let bytes = self.get(&key).await?;
        if bytes.len() > max_bytes {
            return Ok(BoundedObject::TooLarge(
                u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            ));
        }
        Ok(BoundedObject::Bytes(bytes))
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

/// S3 builder 装配（cfg→builder 全量透传；s3 feature 门控，返回未 build 的
/// builder 供单测离线断言 get_config_value）。item 156 根因修复：此前只透传
/// endpoint/bucket/allow_http，object_store 0.14 无凭据时走
/// InstanceCredentialProvider——逐请求 IMDS 探测（PUT http://169.254.169.254/
/// latest/api/token），无该路由的环境（如 WSL 测试网）每请求先 10 连超时
/// （12–15s）后整体失败：uploads 500(9102)、transcript content_ref 外置自
/// P1 部署起从未成功的根因。现显式透传静态凭据（ak/sk 齐备走
/// StaticCredentialProvider，零 IMDS 依赖）；region 缺省 us-east-1（MinIO/
/// RustFS 自建端点签名的兼容安全默认）；凭据留空保留 IMDS/环境凭据语义
/// （真 AWS IAM 部署不受影响）。
#[cfg(feature = "s3")]
fn s3_builder(cfg: &config::StorageSection) -> object_store::aws::AmazonS3Builder {
    let mut builder = object_store::aws::AmazonS3Builder::new()
        .with_endpoint(&cfg.endpoint)
        .with_bucket_name(&cfg.bucket)
        .with_allow_http(true) // RustFS/MinIO 内网 POC 常见 http；生产走 https
        .with_region(cfg.region.clone().unwrap_or_else(|| "us-east-1".into()));
    if let Some(ak) = &cfg.access_key_id {
        builder = builder.with_access_key_id(ak);
    }
    if let Some(sk) = &cfg.secret_access_key {
        builder = builder.with_secret_access_key(sk);
    }
    builder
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

#[cfg(all(test, feature = "local"))]
mod bounded_read_tests {
    use super::*;
    use futures::stream::BoxStream;
    use object_store::{
        CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
        PutMultipartOptions, PutOptions, PutPayload, PutResult, Result as OsResult,
        local::LocalFileSystem,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 计数包装（伪存储）：区分整读（`get_opts(head=false)`）与 HEAD 元信息
    /// （`get_opts(head=true)`——`ObjectStoreExt::head` 的默认实现路径）。
    #[derive(Debug)]
    struct CountingStore {
        inner: LocalFileSystem,
        full_gets: AtomicUsize,
        heads: AtomicUsize,
    }

    impl std::fmt::Display for CountingStore {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "CountingStore({})", self.inner)
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for CountingStore {
        async fn put_opts(
            &self,
            location: &Path,
            payload: PutPayload,
            opts: PutOptions,
        ) -> OsResult<PutResult> {
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: PutMultipartOptions,
        ) -> OsResult<Box<dyn MultipartUpload>> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(&self, location: &Path, options: GetOptions) -> OsResult<GetResult> {
            if options.head {
                self.heads.fetch_add(1, Ordering::SeqCst);
            } else {
                self.full_gets.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, OsResult<Path>>,
        ) -> BoxStream<'static, OsResult<Path>> {
            self.inner.delete_stream(locations)
        }

        fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, OsResult<ObjectMeta>> {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(&self, prefix: Option<&Path>) -> OsResult<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> OsResult<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    fn counting_storage(tag: &str) -> (ObjectStorage, Arc<CountingStore>, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "adk-storage-bounded-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("mkdir root: {e}"));
        let fs = LocalFileSystem::new_with_prefix(&root)
            .unwrap_or_else(|e| panic!("local 后端构造失败: {e}"))
            .with_fsync(true);
        let counting = Arc::new(CountingStore {
            inner: fs,
            full_gets: AtomicUsize::new(0),
            heads: AtomicUsize::new(0),
        });
        let inner: Arc<dyn ObjectStore> = counting.clone();
        (ObjectStorage { inner }, counting, root)
    }

    /// O1：超限对象经 HEAD 元信息预检即拒——**零整读**（伪存储计数器证明
    /// `get_opts(head=false)` 未被调用）；恰好上限放行且整读一次；缺失对象 HEAD
    /// 即失败不触整读。
    #[tokio::test]
    async fn get_bounded_rejects_oversized_by_head_without_full_read() {
        let (storage, counting, root) = counting_storage("o1");
        let limit = 4096usize;
        storage
            .put("events/s1/over.bin", &vec![1u8; limit + 1])
            .await
            .unwrap_or_else(|e| panic!("put over: {e}"));
        assert_eq!(counting.full_gets.load(Ordering::SeqCst), 0);
        assert_eq!(counting.heads.load(Ordering::SeqCst), 0);
        match storage.get_bounded("events/s1/over.bin", limit).await {
            Ok(BoundedObject::TooLarge(size)) => {
                assert_eq!(size, (limit + 1) as u64, "超限尺寸应来自 HEAD 元信息")
            }
            other => panic!("超限对象应预检拒绝，实际 {other:?}"),
        }
        assert_eq!(
            counting.full_gets.load(Ordering::SeqCst),
            0,
            "超限对象不得整读（get_opts(head=false) 零调用）"
        );
        assert_eq!(
            counting.heads.load(Ordering::SeqCst),
            1,
            "超限拒绝应只做一次 HEAD 元信息读取"
        );

        // 边界：恰好上限放行（整读一次，返回 Bytes）
        storage
            .put("events/s1/exact.bin", &vec![2u8; limit])
            .await
            .unwrap_or_else(|e| panic!("put exact: {e}"));
        match storage.get_bounded("events/s1/exact.bin", limit).await {
            Ok(BoundedObject::Bytes(bytes)) => assert_eq!(bytes.len(), limit),
            other => panic!("恰好上限应放行，实际 {other:?}"),
        }
        assert_eq!(
            counting.full_gets.load(Ordering::SeqCst),
            1,
            "放行路径应整读一次"
        );
        assert_eq!(counting.heads.load(Ordering::SeqCst), 2, "放行前一次 HEAD");

        // 缺失对象：HEAD 即失败，不触整读
        assert!(
            storage
                .get_bounded("events/s1/missing.bin", limit)
                .await
                .is_err(),
            "缺失对象应报存储错误"
        );
        assert_eq!(
            counting.full_gets.load(Ordering::SeqCst),
            1,
            "缺失对象不得进入整读"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, feature = "s3"))]
mod s3_builder_tests {
    use super::{ObjectStorage, s3_builder};
    use object_store::aws::AmazonS3ConfigKey;

    /// 夹具：s3 配置（凭据/region 可选——None 即存量无新键形态）。
    fn s3_cfg(creds: Option<(&str, &str)>, region: Option<&str>) -> config::StorageSection {
        let (ak, sk) = creds.map_or((None, None), |(a, s)| (Some(a.into()), Some(s.into())));
        config::StorageSection {
            backend: "s3".into(),
            endpoint: "http://10.0.0.9:9000".into(),
            bucket: "artifacts".into(),
            access_key_id: ak,
            secret_access_key: sk,
            region: region.map(Into::into),
        }
    }

    /// 防回归锚（item 156）：配置→builder 参数全量透传（离线断言
    /// get_config_value，build 前可观测）。
    #[test]
    fn config_credentials_and_region_pass_through_to_builder() {
        let b = s3_builder(&s3_cfg(Some(("ak-test", "sk-test")), Some("ap-east-1")));
        assert_eq!(
            b.get_config_value(&AmazonS3ConfigKey::AccessKeyId)
                .as_deref(),
            Some("ak-test"),
            "access_key_id 必须透传（缺失即 IMDS 探测超时根因）"
        );
        assert_eq!(
            b.get_config_value(&AmazonS3ConfigKey::SecretAccessKey)
                .as_deref(),
            Some("sk-test"),
            "secret_access_key 必须透传"
        );
        assert_eq!(
            b.get_config_value(&AmazonS3ConfigKey::Region).as_deref(),
            Some("ap-east-1"),
            "region 必须透传"
        );
    }

    /// 向后兼容红线（存量无新键配置）：凭据缺省 None（保留 IMDS/环境凭据
    /// 语义，真 AWS IAM 部署不受影响）、region 落 us-east-1 安全默认；
    /// 构造成功（构造不触网，凭据分支选择惰性到请求期）。
    #[test]
    fn legacy_config_defaults_region_and_keeps_imds_semantics() {
        let b = s3_builder(&s3_cfg(None, None));
        assert_eq!(
            b.get_config_value(&AmazonS3ConfigKey::AccessKeyId),
            None,
            "无凭据配置不得凭空造凭据"
        );
        assert_eq!(
            b.get_config_value(&AmazonS3ConfigKey::Region).as_deref(),
            Some("us-east-1"),
            "region 缺省必须落 us-east-1"
        );
        assert!(
            ObjectStorage::new(&s3_cfg(None, None)).is_ok(),
            "存量无新键配置必须照常构造"
        );
    }

    /// 全凭据配置：构造成功（StaticCredentialProvider，请求期零 IMDS 依赖）。
    #[test]
    fn full_credentials_construct_offline() {
        assert!(
            ObjectStorage::new(&s3_cfg(Some(("ak", "sk")), None)).is_ok(),
            "全凭据 s3 配置必须离线构造成功"
        );
    }

    /// 半凭据配置（只配 ak）：build 期显式失败（object_store
    /// MissingSecretAccessKey）——启动即暴露，不留到首请求才报。
    #[test]
    fn partial_credentials_fail_fast_at_build() {
        let mut cfg = s3_cfg(None, None);
        cfg.access_key_id = Some("ak-only".into());
        match ObjectStorage::new(&cfg) {
            Err(util::AppError::ObjectStore(msg)) => {
                assert!(
                    msg.contains("S3 后端构造失败"),
                    "半凭据必须构造期报错：{msg}"
                );
            }
            other => panic!("半凭据配置必须构造失败，实际 {:?}", other.is_ok()),
        }
    }
}
