//! GStreamer 后端在非 Windows 平台的编译占位。
//!
//! 当前真机路径只在 Windows 接通（D3D11 同设备上传）；其它平台开启 `gstreamer` feature
//! 时保持可编译，但 `open` 明确返回不支持。

use std::path::Path;
use std::time::Duration;

use rgpui::{Context, DevicePixels, Size, SurfaceSource};

use crate::Player;

/// GStreamer 解码播放器（非 Windows 占位）。
pub struct GstPlayer {
    _private: (),
}

impl GstPlayer {
    /// 打开媒体文件。当前平台未实现真机路径，固定返回错误。
    pub fn open(_path: impl AsRef<Path>) -> Result<Self, String> {
        Err("GStreamer 后端当前只在 Windows 提供真机播放路径".to_string())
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

    /// 最近一次错误。
    pub fn last_error(&self) -> Option<&str> {
        None
    }

    /// 音频侧错误（占位）。
    pub fn audio_error(&self) -> Option<String> {
        Some("GStreamer 后端当前只在 Windows 提供真机播放路径".to_string())
    }
}

impl Player for GstPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        None
    }

    fn position(&self) -> Duration {
        Duration::ZERO
    }
}
