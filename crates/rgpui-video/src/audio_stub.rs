//! 无音频输出平台的引擎存根：Linux 未启用 `linux-audio` feature、以及 macOS 等平台。
//!
//! 与 [`crate::audio::AudioEngine`] 保持同一 API 形状：播放器接线不用平台分支；
//! 但**不提供任何输出**，错误信息如实报告「未编译音频输出」，不谎称已支持。
//! Linux 启用 `linux-audio`（cpal/ALSA，需 libasound2-dev）后改用真实引擎；
//! Android 走 cpal/AAudio 真实引擎。

use std::path::Path;
use std::time::Duration;

/// 与真实引擎同形状的音频输出设备描述（存根下列表恒为空）。
pub struct AudioOutputDevice {
    /// 稳定设备 ID。
    pub id: String,
    /// 展示名。
    pub name: String,
}

/// 空音频引擎：所有控制是 no-op，位置恒为 `None`（视频因此回落墙钟）。
pub(crate) struct AudioEngine {
    error: Option<String>,
}

/// 未启用的旧下标 API 与统计口仅为与真实引擎保持 API 形状，允许未调用。
#[allow(dead_code)]
impl AudioEngine {
    pub fn start(_path: &Path) -> Self {
        Self::stub()
    }

    pub fn start_uri(_uri: &str) -> Self {
        Self::stub()
    }

    /// 存根错误信息：区分“未编译真实引擎”与“平台未接输出”，不谎称支持。
    fn stub() -> Self {
        #[cfg(target_os = "linux")]
        let reason =
            "Linux 音频输出未编译：需要 feature linux-audio（cpal/ALSA）与系统 libasound2-dev";
        #[cfg(not(target_os = "linux"))]
        let reason = "当前平台音频输出未接入";
        Self {
            error: Some(reason.to_string()),
        }
    }

    pub fn set_playing(&self, _playing: bool) {}

    pub fn set_volume(&self, _volume: f32) {}

    pub fn set_muted(&self, _muted: bool) {}

    pub fn set_rate(&self, _rate: f32) {}

    pub fn output_devices() -> Vec<AudioOutputDevice> {
        Vec::new()
    }

    pub fn set_output_device_id(&self, _id: Option<String>) {}

    pub fn output_device_id(&self) -> Option<String> {
        None
    }

    /// 存根没有音轨可切：与真实引擎保持同名 API 形状。
    pub fn set_audio_track(&self, _track: Option<u32>) {}

    /// 存根永远回到容器默认轨。
    pub fn audio_track(&self) -> Option<u32> {
        None
    }

    // 与真实引擎保留同名兼容 API；存根仅为保持签名一致。
    #[allow(deprecated)]
    pub fn set_output_device(&self, _index: u64) {}

    // 与真实引擎保留同名兼容 API；存根仅为保持签名一致。
    #[allow(deprecated)]
    pub fn output_device(&self) -> u64 {
        0
    }

    pub fn seek(&self, _secs: f64) {}

    pub fn playback_position(&self) -> Option<Duration> {
        None
    }

    /// 存根永远没有真正播完。
    pub fn has_ended(&self) -> bool {
        false
    }

    pub fn last_error(&self) -> Option<String> {
        self.error.clone()
    }

    pub fn played_samples(&self) -> u64 {
        0
    }
}
