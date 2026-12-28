//! 附件输入与归一化入口（设计 §1.2 attachments：图片降采样 + 文档抽取）。
use std::sync::Arc;

use adk_core::{Content, Part};
use serde::{Deserialize, Serialize};
use util::AppResult;
use uuid::Uuid;

/// 文本抽取器窄接口（pdf/docx 由 L3 扩展注入）。
#[async_trait::async_trait]
pub trait TextExtractor: Send + Sync {
    fn supports(&self, mime_type: &str) -> bool;
    async fn extract(&self, bytes: &[u8]) -> AppResult<String>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentInput {
    pub id: Uuid,
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub struct NormalizeConfig {
    pub max_image_side: u32,
    pub max_image_bytes: usize,
    pub max_text_chars: usize,
    pub extractors: Vec<Arc<dyn TextExtractor>>,
}

impl std::fmt::Debug for NormalizeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // extractors 为 dyn trait 对象集合，仅输出数量（无 Debug 约束）。
        f.debug_struct("NormalizeConfig")
            .field("max_image_side", &self.max_image_side)
            .field("max_image_bytes", &self.max_image_bytes)
            .field("max_text_chars", &self.max_text_chars)
            .field("extractors", &self.extractors.len())
            .finish()
    }
}

impl Default for NormalizeConfig {
    fn default() -> Self {
        Self {
            max_image_side: 1568,
            max_image_bytes: 4 * 1024 * 1024,
            max_text_chars: 32 * 1024,
            extractors: Vec::new(),
        }
    }
}

pub struct AttachmentNormalizer {
    cfg: NormalizeConfig,
}

/// 图片内联硬上限（单一事实源 = adk-core `MAX_INLINE_DATA_SIZE` 10MB）：入库面
/// 允许 20MB，归一化面在**两条路径**（image feature 开/关）统一执行本硬限——
/// item 186 期A D2 堵口：此前 struct literal 直构 InlineData 绕过 adk-core 安全
/// 构造器校验，>10MB 图直通 provider 413/400 且错误归因困难。此处显式预检 +
/// 拒绝文案给出唯一可行动作（换更小图片），构造发生在预检之后（安全构造器
/// `Part::inline_data` 的 panic 分支由此不可达）。
const MAX_INLINE_PART_BYTES: usize = adk_core::MAX_INLINE_DATA_SIZE;

impl AttachmentNormalizer {
    pub fn new(cfg: NormalizeConfig) -> Self {
        Self { cfg }
    }

    /// 附件 → adk Part 序列（图片/二进制 → InlineData，文本 → Text）。
    pub async fn normalize(&self, input: &AttachmentInput) -> AppResult<Vec<Part>> {
        let mime = input.mime_type.to_ascii_lowercase();
        if mime.starts_with("image/") {
            return self.image_part(input).map(|p| vec![p]);
        }
        if let Some(text) = self.extract_text(input, &mime).await? {
            let mut body = text;
            if body.chars().count() > self.cfg.max_text_chars {
                let head: String = body.chars().take(self.cfg.max_text_chars).collect();
                body = format!("{head}\n…[已截断]");
            }
            return Ok(vec![Part::Text { text: body }]);
        }
        // 二进制直通路径同样走 10MB 硬限预检（D2：feature 关路径此前零检查）。
        Self::inline_part_checked(mime, input.bytes.clone()).map(|p| vec![p])
    }

    /// 归一化全部附件并包成 user turn 的 Content。
    pub async fn normalize_all(&self, inputs: &[AttachmentInput]) -> AppResult<Content> {
        let mut parts = Vec::new();
        for i in inputs {
            parts.extend(self.normalize(i).await?);
        }
        Ok(Content {
            role: "user".into(),
            parts,
        })
    }

    /// InlineData 构造唯一入口（预检 10MB 内联硬限——此后 struct literal 构造的
    /// `data ≤ MAX_INLINE_PART_BYTES`，adk-core 安全构造器的越限分支不可达）。
    fn inline_part_checked(mime_type: String, data: Vec<u8>) -> AppResult<Part> {
        if data.len() > MAX_INLINE_PART_BYTES {
            return Err(util::AppError::Invalid(format!(
                "图片超过本地内联上限（{}MB）：请压缩后重新上传",
                MAX_INLINE_PART_BYTES / (1024 * 1024)
            )));
        }
        Ok(Part::InlineData {
            mime_type,
            data,
            uri: None,
            annotations: None,
        })
    }

    #[cfg(feature = "image")]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        use image::ImageDecoder as _;
        use image::ImageFormat;
        use image::Limits;
        use image::imageops::FilterType;
        use std::io::Cursor;
        use util::AppError;

        // 入库 20MB / 归一化 4MB 业务值 / adk-core 10MB 内联硬限三口径的期A 归一：
        // 预检只卡 10MB 硬限（>4MB 图入库允许、归一化降采样兜底——item 186 期A2
        // 定稿）；解码资源限额独立收紧（防解压炸弹在 decode 阶段峰值放大）。
        if input.bytes.len() > MAX_INLINE_PART_BYTES {
            return Err(util::AppError::Invalid(format!(
                "图片超过本地内联上限（{}MB）：请压缩后重新上传",
                MAX_INLINE_PART_BYTES / (1024 * 1024)
            )));
        }
        let source_format = image::guess_format(&input.bytes)
            .map_err(|e| AppError::Invalid(format!("图片格式识别失败：{e}")))?;
        // EXIF orientation（feature 转正新增）：竖拍照片方向错乱根治——orientation
        // 从解码器 EXIF chunk 读取，随后 apply_orientation 应用到像素（image crate
        // 不自动应用）。读取向独立轻量解析（不做整图解码）；读取失败保守回退
        // NoTransforms（方向未知按原始像素，decode 失败仍会在下方拒绝）。
        let orientation = image::ImageReader::new(Cursor::new(&input.bytes))
            .with_guessed_format()
            .map_err(|e| AppError::Invalid(format!("图片格式识别失败：{e}")))?
            .into_decoder()
            .and_then(|mut d| d.orientation())
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut reader = image::ImageReader::new(Cursor::new(&input.bytes))
            .with_guessed_format()
            .map_err(|e| AppError::Invalid(format!("图片格式识别失败：{e}")))?;
        let mut limits = Limits::default();
        // 解码分配上限 = 业务字节上限 × 32（≈128MB 像素面，约 16MP×4B）+ 单边
        // 8192 硬帽：防解压炸弹（1MB PNG 声明成 30000×30000）在 decode 峰值撑爆
        // 内存；正常手机照片（≤8K 边）全部可解。
        limits.max_alloc = Some(self.cfg.max_image_bytes.saturating_mul(32) as u64);
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        reader.limits(limits);
        let mut img = reader
            .decode()
            .map_err(|e| AppError::Invalid(format!("图片解码失败：{e}")))?;
        img.apply_orientation(orientation);
        let (w, h) = (img.width(), img.height());
        let side = self.cfg.max_image_side;
        let img = if w.max(h) > side {
            img.resize(side, side, FilterType::Triangle)
        } else {
            img
        };
        // 重编码格式按来源规整（镜像同款取舍，item 186 期A2）：JPEG 来源 → JPEG
        // 重编码（quality 85 保体积——1568 边 JPEG 约 200-500KB，PNG 重编码可达
        // 数 MB）；其余（PNG/GIF/WebP）→ PNG 保 alpha 统一形态。GIF 动帧取首帧
        //（image crate decode 静默取首帧，模型视觉无需动图）。
        let (mime, data) = if source_format == ImageFormat::Jpeg {
            let mut buf = Cursor::new(Vec::new());
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 85);
            img.write_with_encoder(enc)
                .map_err(|e| AppError::Invalid(format!("图片编码失败：{e}")))?;
            ("image/jpeg".to_string(), buf.into_inner())
        } else {
            let mut buf = Cursor::new(Vec::new());
            img.to_rgba8()
                .write_to(&mut buf, ImageFormat::Png)
                .map_err(|e| AppError::Invalid(format!("图片编码失败：{e}")))?;
            ("image/png".to_string(), buf.into_inner())
        };
        Self::inline_part_checked(mime, data)
    }

    #[cfg(not(feature = "image"))]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        // 原始直通路径（image feature 关）：仅保留 10MB 内联硬限预检（D2）——
        // 降采样/EXIF/格式规整随 feature 转正（server-core attachments 面默认开启）。
        Self::inline_part_checked(input.mime_type.to_lowercase(), input.bytes.clone())
    }

    async fn extract_text(&self, input: &AttachmentInput, mime: &str) -> AppResult<Option<String>> {
        if crate::doc::TEXT_MIMES.contains(&mime) {
            let s = crate::doc::extract_utf8(input.bytes.clone())?;
            return Ok(Some(s));
        }
        for ex in &self.cfg.extractors {
            if ex.supports(mime) {
                return ex.extract(&input.bytes).await.map(Some);
            }
        }
        Ok(None)
    }
}

/// Part 序列 → Content（role 默认 user）。
pub fn to_content(parts: Vec<Part>, role: &str) -> Content {
    Content {
        role: role.to_string(),
        parts,
    }
}
