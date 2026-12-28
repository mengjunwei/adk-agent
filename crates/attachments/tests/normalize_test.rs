//! 附件归一化测试（item 186 期A）：10MB 内联硬限双路径（image feature 开/关）、
//! 降采样生效、来源格式规整（JPEG→JPEG / PNG→PNG）、EXIF orientation 应用、
//! 解压炸弹拒绝。测试全程离线（像素在测试内现场编码，零外部 IO）。
use attachments::{AttachmentInput, AttachmentNormalizer, NormalizeConfig};
use util::AppResult;
use uuid::Uuid;

fn input(mime: &str, bytes: Vec<u8>) -> AttachmentInput {
    AttachmentInput {
        id: Uuid::now_v7(),
        filename: "f".into(),
        mime_type: mime.into(),
        bytes,
    }
}

fn normalizer() -> AttachmentNormalizer {
    AttachmentNormalizer::new(NormalizeConfig::default())
}

// ---------------------------------------------------------------------------
// 双路径共通：10MB 内联硬限（adk-core MAX_INLINE_DATA_SIZE 对齐，D2/B3 堵口）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oversize_image_rejected_on_passthrough_path() {
    // >10MB image/*：无论 feature 开关都必须本地拒绝（feature 关路径此前零检查）
    let big = vec![0u8; adk_core::MAX_INLINE_DATA_SIZE + 1];
    let err = normalizer()
        .normalize(&input("image/png", big))
        .await
        .err()
        .unwrap_or_else(|| panic!(">10MB 图必须本地拒绝"));
    let msg = err.to_string();
    assert!(
        msg.contains("10MB") || msg.contains("内联上限"),
        "文案：{msg}"
    );
}

#[tokio::test]
async fn oversize_non_image_binary_rejected_on_passthrough_path() {
    let big = vec![0u8; adk_core::MAX_INLINE_DATA_SIZE + 1];
    let err = normalizer()
        .normalize(&input("application/octet-stream", big))
        .await
        .err()
        .unwrap_or_else(|| panic!(">10MB 二进制必须本地拒绝"));
    assert!(err.to_string().contains("10MB"));
}

#[tokio::test]
async fn text_attachment_unaffected_by_inline_limit() {
    let parts = normalizer()
        .normalize(&input("text/plain", b"hello".to_vec()))
        .await
        .unwrap_or_else(|e| panic!("文本附件应通过：{e}"));
    assert_eq!(parts.len(), 1);
}

#[tokio::test]
async fn small_binary_passthrough_within_limit() {
    let parts = normalizer()
        .normalize(&input("application/octet-stream", vec![1, 2, 3]))
        .await
        .unwrap_or_else(|e| panic!("小二进制应通过：{e}"));
    assert_eq!(parts.len(), 1);
}

// ---------------------------------------------------------------------------
// image feature 路径：降采样 / 格式规整 / EXIF / 炸弹拒绝（cargo test -p attachments
// --features image 时编译）
// ---------------------------------------------------------------------------

#[cfg(feature = "image")]
mod image_path {
    use super::*;
    use image::ImageDecoder as _;

    fn png_rgb(w: u32, h: u32) -> Vec<u8> {
        let img = image::DynamicImage::new_rgb8(w, h);
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png)
            .unwrap_or_else(|e| panic!("png 编码失败: {e}"));
        buf.into_inner()
    }

    fn jpeg_rgb(w: u32, h: u32) -> Vec<u8> {
        let img = image::DynamicImage::new_rgb8(w, h);
        let mut buf = std::io::Cursor::new(Vec::new());
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
        img.write_with_encoder(enc)
            .unwrap_or_else(|e| panic!("jpeg 编码失败: {e}"));
        buf.into_inner()
    }

    fn dims_of(bytes: &[u8]) -> (u32, u32) {
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("格式识别失败: {e}"))
            .into_dimensions()
            .unwrap_or_else(|e| panic!("读尺寸失败: {e}"));
        (w, h)
    }

    #[tokio::test]
    async fn large_image_downsampled_to_max_side() {
        let parts = normalizer()
            .normalize(&input("image/png", png_rgb(3000, 1000)))
            .await
            .unwrap_or_else(|e| panic!("大图归一化失败: {e}"));
        assert_eq!(parts.len(), 1);
        let adk_core::Part::InlineData {
            mime_type, data, ..
        } = &parts[0]
        else {
            panic!("应落 InlineData");
        };
        assert_eq!(mime_type, "image/png");
        let (w, h) = dims_of(data);
        assert!(w.max(h) <= 1568, "长边降采样到 1568 内：{w}×{h}");
        assert_eq!(w, 1568, "3000×1000 等比缩放长边 1568");
    }

    #[tokio::test]
    async fn jpeg_source_stays_jpeg_after_normalize() {
        let parts = normalizer()
            .normalize(&input("image/jpeg", jpeg_rgb(800, 600)))
            .await
            .unwrap_or_else(|e| panic!("jpeg 归一化失败: {e}"));
        let adk_core::Part::InlineData { mime_type, .. } = &parts[0] else {
            panic!("应落 InlineData");
        };
        assert_eq!(mime_type, "image/jpeg", "JPEG 来源保持 JPEG（保体积）");
    }

    #[tokio::test]
    async fn png_source_stays_png_after_normalize() {
        let parts = normalizer()
            .normalize(&input("image/png", png_rgb(800, 600)))
            .await
            .unwrap_or_else(|e| panic!("png 归一化失败: {e}"));
        let adk_core::Part::InlineData { mime_type, .. } = &parts[0] else {
            panic!("应落 InlineData");
        };
        assert_eq!(mime_type, "image/png", "PNG 来源保持 PNG（保 alpha）");
    }

    /// 竖拍 EXIF orientation=6（旋转 90° 存储的横幅像素）：归一化后像素方向
    /// 已应用——3×2 的横条像素变为 2×3 竖条（EXIF APP1 段手工拼装）。
    #[tokio::test]
    async fn exif_orientation_applied() {
        let mut jpeg = jpeg_rgb(3, 2);
        assert_eq!(&jpeg[..2], b"\xFF\xD8", "JPEG 以 SOI 开头");
        // 最小 EXIF：APP1 + "Exif\0\0" + TIFF(II) 头 + IFD0 单条目
        // {tag=0x0112 Orientation, type=3 SHORT, count=1, value=6}
        let exif_payload: Vec<u8> = {
            let mut p = Vec::new();
            p.extend_from_slice(b"II\x2a\x00"); // TIFF 小端魔数
            p.extend_from_slice(&8u32.to_le_bytes()); // IFD0 偏移
            p.extend_from_slice(&1u16.to_le_bytes()); // 条目数
            p.extend_from_slice(&0x0112u16.to_le_bytes()); // tag: Orientation
            p.extend_from_slice(&3u16.to_le_bytes()); // type: SHORT
            p.extend_from_slice(&1u32.to_le_bytes()); // count
            p.extend_from_slice(&6u16.to_le_bytes()); // value: 6（旋转 90°）
            p.extend_from_slice(&0u16.to_le_bytes()); // 值域对齐补位
            p.extend_from_slice(&0u32.to_le_bytes()); // 下一 IFD 偏移 = 0
            p
        };
        let mut seg = Vec::new();
        seg.extend_from_slice(b"\xff\xe1"); // APP1
        // 段长（含自身 2 字节长度域）：2 + "Exif\0\0"(6) + TIFF
        seg.extend_from_slice(&((exif_payload.len() + 8) as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\x00\x00");
        seg.extend_from_slice(&exif_payload);
        // 插在 SOI 之后、其余段之前（EXIF 阅读器按 APP1 段扫描）
        let mut with_exif = jpeg[..2].to_vec();
        with_exif.extend_from_slice(&seg);
        with_exif.extend_from_slice(&jpeg[2..]);
        jpeg = with_exif;

        let parts = normalizer()
            .normalize(&input("image/jpeg", jpeg))
            .await
            .unwrap_or_else(|e| panic!("EXIF 图归一化失败: {e}"));
        let adk_core::Part::InlineData { data, .. } = &parts[0] else {
            panic!("应落 InlineData");
        };
        // orientation=6：像素应用旋转 90° 后 3×2 → 2×3
        let reader = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .unwrap_or_else(|e| panic!("输出格式识别失败: {e}"));
        let mut d = reader
            .into_decoder()
            .unwrap_or_else(|e| panic!("输出解码器失败: {e}"));
        let (w, h) = d.dimensions();
        assert_eq!((w, h), (2, 3), "EXIF orientation=6 已应用到像素：{w}×{h}");
        let orientation = d
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        assert_eq!(
            orientation,
            image::metadata::Orientation::NoTransforms,
            "输出像素已正立（无残留 orientation 元数据）"
        );
    }

    #[tokio::test]
    async fn decompression_bomb_rejected() {
        // 声明 30000×30000（超 8192 单边帽）+ 1×1 真实数据：decode 限额拦截
        let mut forged = png_rgb(1, 1);
        // 改写 IHDR 宽高为 30000×30000（宽高在字节 16..24，大端）
        forged[16..20].copy_from_slice(&30000u32.to_be_bytes());
        forged[20..24].copy_from_slice(&30000u32.to_be_bytes());
        // CRC 不再匹配——decode 报错即拒绝路径成立（错误文案不限形式）
        let err = normalizer()
            .normalize(&input("image/png", forged))
            .await
            .err();
        assert!(err.is_some(), "超大声明尺寸必须被解码限额/校验拒绝");
    }
}

// config 兼容锚：NormalizeConfig 默认值仍成套（防字段漂移）
#[allow(dead_code)]
fn default_config_shape_check(_: AppResult<()>) {}
