//! # rgpui-recorder
//!
//! 音频录制的**一行封装**：设备枚举、系统回环 / 麦克风采集、重采样混音、
//! 动态设备切换（插拔 / 默认输出变更）与 WAV 落盘都在内部完成。
//!
//! ```ignore
//! use rgpui_recorder::{AudioRecordConfig, AudioSource, record_audio};
//!
//! // 最简单：录系统默认输出的声音，跟随系统默认设备切换
//! let recording = record_audio(AudioRecordConfig::new("out.wav"))?;
//! // ... 做别的事 ...
//! let summary = recording.stop()?;
//!
//! // 或者录所有输出设备（送到耳机 / 显示器都录得到）
//! let recording = record_audio(
//!     AudioRecordConfig::new("out.wav").source(AudioSource::AllOutputs),
//! )?;
//! ```
//!
//! 设备变化是动态的：录制中每秒重查设备，默认输出（或所有输出设备）变化时
//! 自动接入新设备、移除消失的设备；时间线补静音，文件不中断、不换段。
//!
//! 输出格式按扩展名推断：`.wav`（默认）/ `.aac` / `.m4a` / `.mp3`。
//!
//! 录屏用 [`ScreenRecording`]：把 RGBA 帧（可来自 `rgpui::ScreenCaptureSource` 回调，
//! 经 `frame_sink()` 推入）编码为 H.264 并封装 MP4，可选同时录音（AAC）。

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod capture;
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
)))]
mod capture_stub;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod clock;
mod config;
mod edit;
mod frame;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod screen;
mod screenshot;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod sink;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod timeline;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod wav;

#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
pub use capture::{Recording, record_audio};
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
)))]
pub use capture_stub::{Recording, record_audio};
pub use config::{AudioRecordConfig, AudioSource, RecorderError, RecordingSummary};
pub use edit::{crop, flip_horizontal, flip_vertical, resize, rotate};
pub use frame::RgbaFrame;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
pub use screen::{FrameSink, ScreenRecordConfig, ScreenRecording};
pub use screenshot::save_screenshot;

/// 录制系统声音（跟随系统默认输出设备），写入 `path`（格式按扩展名推断）。
pub fn record_system_audio(
    path: impl Into<std::path::PathBuf>,
) -> Result<Recording, RecorderError> {
    record_audio(AudioRecordConfig::new(path))
}

/// 录制默认麦克风，写入 `path`（格式按扩展名推断）。
pub fn record_microphone(path: impl Into<std::path::PathBuf>) -> Result<Recording, RecorderError> {
    record_audio(AudioRecordConfig::new(path).source(AudioSource::Microphone))
}
