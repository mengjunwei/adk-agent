//! screenshot 宿主实现（item 186 期B：三重沉睡唤醒之二——ScreenCapturer 落地）：
//! xcap 跨平台屏幕捕获（Windows GDI/DXGI、macOS ScreenCaptureKit、Linux
//! X11/Wayland）——**零本地推理**（owner 2026-12-28 约束：仅捕获像素，不做任何
//! 本地模型推理；视觉理解恒走远程 provider）。
//!
//! 捕获在 `spawn_blocking` 里跑（Win32 GDI/SCStream 为阻塞调用），产出后立即
//! 限幅（长边 [`tools::builtin::SCREENSHOT_MAX_SIDE`]，Triangle 等比）+ PNG 重
//! 编码——体积决定 inline_data 与翻译层落库副本的上界，防超大屏放大。
use std::sync::Arc;

use tools::builtin::{CaptureOutput, ScreenCapturer};
use util::{AppError, AppResult};

/// xcap 主显示器捕获器（装配面：server-core `screenshot` feature 开启时注入
/// [`tools::builtin::BuiltinConfig::capturer`]）。
#[derive(Debug, Default)]
pub struct XCapCapturer;

impl XCapCapturer {
    pub fn new() -> Self {
        Self
    }
}

/// 捕获 + 限幅 + PNG 编码（阻塞段；调用方包 spawn_blocking）。
fn capture_blocking() -> Result<CaptureOutput, String> {
    use image::ImageEncoder as _;
    let monitors = xcap::Monitor::all().map_err(|e| format!("枚举显示器失败：{e}"))?;
    let monitor = monitors
        .into_iter()
        .next()
        .ok_or_else(|| "无可用显示器".to_string())?;
    let img = monitor
        .capture_image()
        .map_err(|e| format!("屏幕捕获失败：{e}"))?;
    let (w, h) = (img.width(), img.height());
    // 限幅：长边超 SCREENSHOT_MAX_SIDE 等比缩（Triangle，与归一化面同档）——
    // OS 已返回像素数据（无解码放大面），限幅即体积上界
    let img = if w.max(h) > tools::builtin::SCREENSHOT_MAX_SIDE {
        let side = tools::builtin::SCREENSHOT_MAX_SIDE;
        let scale = f64::from(side) / f64::from(w.max(h));
        let (nw, nh) = (
            ((f64::from(w) * scale).round() as u32).max(1),
            ((f64::from(h) * scale).round() as u32).max(1),
        );
        image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let (w, h) = (img.width(), img.height());
    let mut buf = std::io::Cursor::new(Vec::new());
    let enc = image::codecs::png::PngEncoder::new(&mut buf);
    enc.write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG 编码失败：{e}"))?;
    Ok(CaptureOutput {
        mime_type: "image/png".into(),
        bytes: buf.into_inner(),
        width: w,
        height: h,
    })
}

#[async_trait::async_trait]
impl ScreenCapturer for XCapCapturer {
    async fn capture(&self) -> AppResult<CaptureOutput> {
        tokio::task::spawn_blocking(capture_blocking)
            .await
            .map_err(|e| AppError::Internal(format!("捕获任务中断：{e}")))?
            .map_err(AppError::Invalid)
    }
}

/// 装配便捷入口：`Option<Arc<dyn ScreenCapturer>>`（feature 关闭 → None——
/// BuiltinConfig.capturer 缺席，screenshot 工具不注册，模型自然不调用）。
pub fn capturer_if_enabled() -> Option<Arc<dyn ScreenCapturer>> {
    #[cfg(feature = "screenshot")]
    {
        Some(Arc::new(XCapCapturer::new()) as Arc<dyn ScreenCapturer>)
    }
    #[cfg(not(feature = "screenshot"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真机捕获冒烟（CI 无显示器的环境会 Err——只断言不 panic，产出时验形态）。
    #[tokio::test]
    async fn capture_smoke_bounded_shape() {
        let out = XCapCapturer::new().capture().await;
        match out {
            Ok(shot) => {
                assert_eq!(shot.mime_type, "image/png");
                assert!(shot.width >= 1 && shot.height >= 1);
                assert!(
                    shot.width.max(shot.height) <= tools::builtin::SCREENSHOT_MAX_SIDE,
                    "限幅生效：{}x{}",
                    shot.width,
                    shot.height
                );
                assert!(!shot.bytes.is_empty());
                assert_eq!(&shot.bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG magic");
            }
            Err(_) => {
                // 无显示器环境（CI headless）允许失败——工具运行面会转
                // tool.screenshot.failed 错误回执
            }
        }
    }
}
