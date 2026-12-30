//! 截图落盘：把一帧 RGBA 画面保存为图片（复用 `ruzora-video` 的图片桥接）。

use std::path::Path;

use ruzora_video::PixelFormat;
use ruzora_video::VideoFrame;
use ruzora_video::image_io::save_frame_as_image;

use crate::config::RecorderError;
use crate::frame::RgbaFrame;

/// 把一帧 RGBA 画面保存为 PNG（按扩展名推断格式，通常以 `.png` 结尾）。
///
/// 这层只负责编码与落盘：画面来源（例如 `rgpui::ScreenCaptureSource` 的首帧）
/// 由调用方转成 [`RgbaFrame`] 后传入。底层复用
/// `ruzora_video::image_io::save_frame_as_image`（image crate）。
pub fn save_screenshot(frame: &RgbaFrame, path: impl AsRef<Path>) -> Result<(), RecorderError> {
    let path = path.as_ref();
    let path_str = path
        .to_str()
        .ok_or_else(|| RecorderError::Config(format!("截图路径不是有效 UTF-8: {path:?}")))?;
    let image_frame = VideoFrame::from_data(
        frame.width,
        frame.height,
        PixelFormat::Rgba8,
        frame.pixels.clone(),
    );
    save_frame_as_image(&image_frame, path_str)
        .map_err(|error| RecorderError::Io(format!("保存截图失败: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_png_and_reads_it_back() {
        let path = std::env::temp_dir().join("rgpui-recorder-screenshot-test.png");
        let frame = RgbaFrame::solid(8, 6, [10, 200, 30, 255]);
        let saved = save_screenshot(&frame, &path);
        assert!(saved.is_ok(), "保存截图失败: {saved:?}");

        let loaded = ruzora_video::image_io::load_image_file(path.to_str().unwrap_or_default());
        let _ = std::fs::remove_file(&path);
        assert!(loaded.is_ok(), "读回截图失败");
        let Ok(image) = loaded else { return };
        assert_eq!(image.width, 8);
        assert_eq!(image.height, 6);
        assert_eq!(&image.data[..4], &[10, 200, 30, 255]);
    }
}
