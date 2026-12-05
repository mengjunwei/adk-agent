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
        Ok(vec![Part::InlineData {
            mime_type: mime,
            data: input.bytes.clone(),
            uri: None,
            annotations: None,
        }])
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

    #[cfg(feature = "image")]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        use image::ImageFormat;
        use image::imageops::FilterType;
        use image::io::Limits;
        use std::io::Cursor;
        use util::AppError;

        // 解码前先卡业务上限：避免超大输入走完 解码+resize+重编码 全程才被拒
        // （解压炸弹在 decode 阶段峰值最高）；同时显式收紧解码器资源限额
        //（image 0.25 的 `limits` 是 &mut self setter，先构造 reader 再设置）。
        if input.bytes.len() > self.cfg.max_image_bytes {
            return Err(AppError::Invalid("图片超过大小上限".into()));
        }
        let mut reader = image::ImageReader::new(Cursor::new(&input.bytes))
            .with_guessed_format()
            .map_err(|e| AppError::Invalid(format!("图片格式识别失败：{e}")))?;
        let mut limits = Limits::default();
        // 解码分配上限收紧到业务上限的 8 倍（像素展开余量），防解压炸弹放大
        limits.max_alloc = Some(self.cfg.max_image_bytes.saturating_mul(8) as u64);
        reader.limits(limits);
        let img = reader
            .decode()
            .map_err(|e| AppError::Invalid(format!("图片解码失败：{e}")))?;
        let (w, h) = (img.width(), img.height());
        let side = self.cfg.max_image_side;
        let img = if w.max(h) > side {
            img.resize(side, side, FilterType::Triangle)
        } else {
            img
        };
        let mut buf = Cursor::new(Vec::new());
        // 统一 PNG 编码（保留 alpha；JPEG 有损规整留 L3 策略）
        img.to_rgba8()
            .write_to(&mut buf, ImageFormat::Png)
            .map_err(|e| AppError::Invalid(format!("图片编码失败：{e}")))?;
        let data = buf.into_inner();
        if data.len() > self.cfg.max_image_bytes {
            return Err(AppError::Invalid("图片超限".into()));
        }
        Ok(Part::InlineData {
            mime_type: "image/png".into(),
            data,
            uri: None,
            annotations: None,
        })
    }

    #[cfg(not(feature = "image"))]
    fn image_part(&self, input: &AttachmentInput) -> AppResult<Part> {
        Ok(Part::InlineData {
            mime_type: input.mime_type.to_lowercase(),
            data: input.bytes.clone(),
            uri: None,
            annotations: None,
        })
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
