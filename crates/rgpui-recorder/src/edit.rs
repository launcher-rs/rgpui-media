//! 图片编辑：裁剪 / 缩放 / 旋转 / 翻转，输入输出都是 [`RgbaFrame`]。
//!
//! 底层复用 `ruzora_video` 的滤镜（`CropFilter` / `ScaleFilter` / `RotateFilter`），
//! 本模块只做 `RgbaFrame` ↔ `ruzora_video::VideoFrame` 的转换与错误映射。

use ruzora_video::filters::{CropFilter, RotateFilter, Rotation, ScaleFilter};
use ruzora_video::{PixelFormat, VideoFilter, VideoFrame};

use crate::config::RecorderError;
use crate::frame::RgbaFrame;

fn to_video(frame: &RgbaFrame) -> VideoFrame {
    VideoFrame::from_data(
        frame.width,
        frame.height,
        PixelFormat::Rgba8,
        frame.pixels.clone(),
    )
}

fn from_video(frame: VideoFrame) -> Result<RgbaFrame, RecorderError> {
    if frame.format != PixelFormat::Rgba8 {
        return Err(RecorderError::Backend(format!(
            "编辑结果不是 RGBA8：{:?}",
            frame.format
        )));
    }
    RgbaFrame::new(frame.width, frame.height, frame.data)
}

/// 裁剪：从 `(x, y)` 起取 `width x height` 的区域。
pub fn crop(
    frame: &RgbaFrame,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<RgbaFrame, RecorderError> {
    if width == 0 || height == 0 {
        return Err(RecorderError::Config("裁剪尺寸必须非零".to_string()));
    }
    let output = CropFilter::new(x, y, width, height)
        .process(&to_video(frame))
        .map_err(|error| RecorderError::Backend(format!("裁剪失败: {error}")))?;
    from_video(output)
}

/// 缩放到指定尺寸（双线性插值）。
pub fn resize(frame: &RgbaFrame, width: u32, height: u32) -> Result<RgbaFrame, RecorderError> {
    if width == 0 || height == 0 {
        return Err(RecorderError::Config("缩放尺寸必须非零".to_string()));
    }
    let output = ScaleFilter::new(width, height)
        .process(&to_video(frame))
        .map_err(|error| RecorderError::Backend(format!("缩放失败: {error}")))?;
    from_video(output)
}

/// 顺时针旋转（只接受 90 的倍数：0 / 90 / 180 / 270）。
pub fn rotate(frame: &RgbaFrame, degrees: u32) -> Result<RgbaFrame, RecorderError> {
    let rotation = match degrees % 360 {
        0 => Rotation::Degree0,
        90 => Rotation::Degree90,
        180 => Rotation::Degree180,
        270 => Rotation::Degree270,
        other => {
            return Err(RecorderError::Config(format!(
                "不支持的旋转角度: {other}（仅支持 90 的倍数）"
            )));
        }
    };
    let output = RotateFilter::with_rotation(rotation)
        .process(&to_video(frame))
        .map_err(|error| RecorderError::Backend(format!("旋转失败: {error}")))?;
    from_video(output)
}

/// 左右镜像（水平翻转）。
pub fn flip_horizontal(frame: &RgbaFrame) -> Result<RgbaFrame, RecorderError> {
    flip(frame, true, false)
}

/// 上下镜像（垂直翻转）。
pub fn flip_vertical(frame: &RgbaFrame) -> Result<RgbaFrame, RecorderError> {
    flip(frame, false, true)
}

/// 翻转实现：直接按像素搬运。
///
/// 注：`ruzora-video 0.3.0` 的 `RotateFilter::with_flip` 在打包像素格式路径下把
/// 正向映射当成了逆映射（翻转后结果与输入相同），因此这里先用本地的像素翻转，
/// 等上游修复后再切回滤镜。
fn flip(frame: &RgbaFrame, horizontal: bool, vertical: bool) -> Result<RgbaFrame, RecorderError> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let mut pixels = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let src_x = if horizontal { width - 1 - x } else { x };
            let src_y = if vertical { height - 1 - y } else { y };
            let src = (src_y * width + src_x) * 4;
            let dst = (y * width + x) * 4;
            pixels[dst..dst + 4].copy_from_slice(&frame.pixels[src..src + 4]);
        }
    }
    Ok(RgbaFrame {
        width: frame.width,
        height: frame.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用 `(x, y)` 唯一编码的 4x4 合成帧：R = x、G = y、B = 0x40。
    fn encoded_frame() -> RgbaFrame {
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u32 {
            for x in 0..4u32 {
                pixels.extend_from_slice(&[x as u8, y as u8, 0x40, 255]);
            }
        }
        RgbaFrame {
            width: 4,
            height: 4,
            pixels,
        }
    }

    fn pixel(frame: &RgbaFrame, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * frame.width + x) * 4) as usize;
        [
            frame.pixels[offset],
            frame.pixels[offset + 1],
            frame.pixels[offset + 2],
            frame.pixels[offset + 3],
        ]
    }

    #[test]
    fn crop_keeps_requested_region() {
        let source = encoded_frame();
        let cropped = crop(&source, 1, 2, 2, 2);
        assert!(cropped.is_ok(), "裁剪失败: {cropped:?}");
        let Ok(cropped) = cropped else { return };
        assert_eq!((cropped.width, cropped.height), (2, 2));
        assert_eq!(pixel(&cropped, 0, 0), [1, 2, 0x40, 255]);
        assert_eq!(pixel(&cropped, 1, 1), [2, 3, 0x40, 255]);
    }

    #[test]
    fn crop_out_of_bounds_is_an_error() {
        let source = encoded_frame();
        assert!(crop(&source, 3, 0, 2, 2).is_err());
        assert!(crop(&source, 0, 0, 0, 2).is_err());
    }

    #[test]
    fn resize_changes_dimensions_and_keeps_solid_color() {
        let source = RgbaFrame::solid(2, 2, [10, 20, 30, 255]);
        let resized = resize(&source, 4, 3);
        assert!(resized.is_ok(), "缩放失败: {resized:?}");
        let Ok(resized) = resized else { return };
        assert_eq!((resized.width, resized.height), (4, 3));
        for y in 0..resized.height {
            for x in 0..resized.width {
                assert_eq!(pixel(&resized, x, y), [10, 20, 30, 255]);
            }
        }
    }

    #[test]
    fn rotate_swaps_dimensions_and_moves_pixels() {
        let source = encoded_frame();
        let rotated = rotate(&source, 90);
        assert!(rotated.is_ok(), "旋转失败: {rotated:?}");
        let Ok(rotated) = rotated else { return };
        assert_eq!((rotated.width, rotated.height), (4, 4));
        // 顺时针 90°：原 (0, 0) 应落到右上角 (3, 0)。
        assert_eq!(pixel(&rotated, 3, 0), pixel(&source, 0, 0));
        assert!(rotate(&source, 45).is_err());
    }

    #[test]
    fn flip_horizontal_reverses_columns() {
        let source = encoded_frame();
        let flipped = flip_horizontal(&source);
        assert!(flipped.is_ok(), "翻转失败: {flipped:?}");
        let Ok(flipped) = flipped else { return };
        assert_eq!(pixel(&flipped, 0, 0), pixel(&source, 3, 0));
        assert_eq!(pixel(&flipped, 3, 1), pixel(&source, 0, 1));
    }
}
