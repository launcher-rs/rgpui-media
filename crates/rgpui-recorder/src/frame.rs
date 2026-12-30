//! 录屏 / 截图共用的 RGBA 帧类型。

use crate::config::RecorderError;

/// 一帧 RGBA 画面（可由 `rgpui::ScreenCaptureFrame::to_rgba` 转换而来）。
#[derive(Clone, Debug)]
pub struct RgbaFrame {
    /// 宽度（像素）。
    pub width: u32,
    /// 高度（像素）。
    pub height: u32,
    /// 行主序 RGBA 像素（长度 = width * height * 4）。
    pub pixels: Vec<u8>,
}

impl RgbaFrame {
    /// 从 RGBA 缓冲构造一帧并校验长度。
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, RecorderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || pixels.len() < expected {
            return Err(RecorderError::Config(format!(
                "RGBA 帧数据不足: {width}x{height} 需要 {expected} 字节，实际 {}",
                pixels.len()
            )));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// 纯色画面（测试 / 占位用）。
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..(width as usize * height as usize) {
            pixels.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            pixels,
        }
    }
}
