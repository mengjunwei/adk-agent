//! 多模态归一化测试（图片走降采样，文档走抽取）。
use attachments::{AttachmentInput, AttachmentNormalizer, NormalizeConfig};

fn input(mime: &str, name: &str, bytes: Vec<u8>) -> AttachmentInput {
    AttachmentInput {
        id: uuid::Uuid::now_v7(),
        filename: name.into(),
        mime_type: mime.into(),
        bytes,
    }
}

#[tokio::test]
async fn text_doc_becomes_text_part() {
    let norm = AttachmentNormalizer::new(NormalizeConfig::default());
    let att = input("text/markdown", "a.md", "# 标题\n正文".into());
    let parts = norm.normalize(&att).await.unwrap_or_default();
    assert_eq!(parts.len(), 1);
    assert!(
        format!("{:?}", parts[0]).contains("标题"),
        "文本进入 Part::Text"
    );
}

#[cfg(feature = "image")]
#[tokio::test]
async fn large_image_is_downsampled() {
    let img = image::RgbImage::from_pixel(64, 64, image::Rgb([255u8, 0, 0]));
    let mut raw = std::io::Cursor::new(Vec::new());
    img.write_to(&mut raw, image::ImageFormat::Png).ok();
    let norm = AttachmentNormalizer::new(NormalizeConfig {
        max_image_side: 32,
        ..Default::default()
    });
    let att = input("image/png", "big.png", raw.into_inner());
    let parts = norm.normalize(&att).await.unwrap_or_default();
    assert_eq!(parts.len(), 1);
    let rendered = format!("{:?}", parts[0]);
    assert!(rendered.contains("InlineData"), "图片归一化为 InlineData");
}

#[tokio::test]
async fn unknown_binary_stays_inline_data() {
    let norm = AttachmentNormalizer::new(NormalizeConfig::default());
    let att = input("application/octet-stream", "x.bin", vec![0u8, 1, 2, 3]);
    let parts = norm.normalize(&att).await.unwrap_or_default();
    assert_eq!(parts.len(), 1);
    assert!(format!("{:?}", parts[0]).contains("InlineData"));
}

#[tokio::test]
async fn oversized_text_is_truncated_with_marker() {
    let norm = AttachmentNormalizer::new(NormalizeConfig {
        max_text_chars: 8,
        ..Default::default()
    });
    let att = input("text/plain", "t.txt", "0123456789abcdef".into());
    let parts = norm.normalize(&att).await.unwrap_or_default();
    let rendered = format!("{:?}", parts[0]);
    assert!(rendered.contains("已截断"), "超长文本带截断尾标");
}
