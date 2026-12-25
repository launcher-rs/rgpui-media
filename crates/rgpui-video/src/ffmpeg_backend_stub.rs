//! FFmpeg 后端在非 Windows 平台的编译占位。
//!
//! 当前 FFmpeg 真机路径只在 Windows 接通（D3D11 同设备上传 + WASAPI 音频）；
//! 其它平台开启 `ffmpeg` feature 时保持可编译，但 `open` 明确返回不支持。

use std::path::Path;
use std::time::Duration;

use rgpui::{Context, DevicePixels, Size, SurfaceSource};

use crate::Player;

/// FFmpeg 解码后端（非 Windows 占位）。
pub struct FfmpegPlayer {
    _private: (),
}

impl FfmpegPlayer {
    /// 打开媒体文件。当前平台未实现真机路径，固定返回错误。
    pub fn open(_path: impl AsRef<Path>) -> Result<Self, String> {
        Err("FFmpeg 后端当前只在 Windows 提供真机播放路径".to_string())
    }

    /// 视频尺寸（物理像素）。
    pub fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(0),
            height: DevicePixels(0),
        }
    }

    /// 启动控制条心跳（占位无操作）。
    pub fn start_heartbeat(&mut self, _cx: &mut Context<Self>) {}

    /// 画面与音频位置的差值快照（占位无音频主时钟）。
    pub fn av_sync_delta_secs(&self) -> Option<f64> {
        None
    }

    /// 最近一次错误。
    pub fn last_error(&self) -> Option<&str> {
        None
    }

    /// 音频侧错误。
    pub fn audio_error(&self) -> Option<String> {
        Some("FFmpeg 后端当前只在 Windows 提供真机播放路径".to_string())
    }
}

impl Player for FfmpegPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        None
    }

    fn position(&self) -> Duration {
        Duration::ZERO
    }
}
