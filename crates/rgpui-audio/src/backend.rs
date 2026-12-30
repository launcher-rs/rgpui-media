//! 音频后端边界：[`AudioBackend`] trait 与无设备降级实现 [`SilentBackend`]。
//!
//! 调度层（混音总线、SFX 池、BGM 状态机、2D 声像）只依赖本 trait 的语义，不依赖
//! 具体声卡或解码库。真实输出后端（cpal + `ruzora-audio`）由本仓库媒体层实现；
//! 无声卡 / 未接输出平台使用 [`SilentBackend`]，所有调用安全降级、不 panic。

use crate::error::AudioError;
use crate::ids::{AudioSourceId, VoiceId};

/// 一次语音播放的参数（调度层已乘好总线音量与淡入淡出）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackParams {
    /// 线性增益 `0.0..=1.0`。
    pub gain: f32,
    /// 声像 `-1.0`（全左）..=`0.0`（居中）..=`1.0`（全右）。
    pub pan: f32,
    /// 是否循环播放。
    pub looping: bool,
    /// 起始偏移（秒，`0` 表示从头播放）。
    pub start_secs: f32,
    /// 播放速率 / 音调倍率 `0.25..=4.0`（`1.0` 为原速；大于 1 变快且变调）。
    pub pitch: f32,
}

impl Default for PlaybackParams {
    /// 默认参数：满音量、居中、不循环、从头播放、原速。
    fn default() -> Self {
        Self {
            gain: 1.0,
            pan: 0.0,
            looping: false,
            start_secs: 0.0,
            pitch: 1.0,
        }
    }
}

impl PlaybackParams {
    /// 按协议范围钳制参数（增益 `0..=1`、声像 `-1..=1`、起点 `>=0`、音调 `0.25..=4.0`）。
    ///
    /// 各字段本身是公开的，后端实现入口应调用本方法，避免越界值传到 DSP。
    pub fn clamped(mut self) -> Self {
        self.gain = self.gain.clamp(0.0, 1.0);
        self.pan = self.pan.clamp(-1.0, 1.0);
        self.start_secs = self.start_secs.max(0.0);
        self.pitch = if self.pitch.is_finite() {
            self.pitch.clamp(0.25, 4.0)
        } else {
            1.0
        };
        self
    }
}

/// 音频输出后端：解码与声卡输出的抽象边界。
///
/// 这是调度层与平台/声卡之间唯一的接缝：
/// - 真实后端（cpal 设备枚举、环形缓冲、音频线程、`ruzora-audio` 解码接入）实现本 trait；
/// - 降级后端 [`SilentBackend`] 空实现，保证无设备环境不 panic；
/// - 测试可写脚本后端记录调用顺序，不需要真实声卡。
///
/// 实现约定：`stop` / `set_gain` / `set_pan` 遇到未知 `VoiceId` 必须是安全 no-op（不 panic）；
/// `set_gain` / `set_pan` 收到越界值时自行钳制；`play` 失败返回 [`AudioError`] 而不是 panic。
pub trait AudioBackend {
    /// 输出设备的采样率（Hz）。
    fn sample_rate(&self) -> u32;

    /// 基于 `source` 启动一个语音播放，返回用于后续控制的句柄。
    ///
    /// `params` 可能含越界值，实现方应先 [`PlaybackParams::clamped`]。
    fn play(
        &mut self,
        source: &AudioSourceId,
        params: PlaybackParams,
    ) -> Result<VoiceId, AudioError>;

    /// 停止并释放语音；未知句柄是安全 no-op。
    fn stop(&mut self, voice: VoiceId);

    /// 更新语音增益（`0.0..=1.0`，越界钳制）。
    fn set_gain(&mut self, voice: VoiceId, gain: f32);

    /// 更新语音声像（`-1.0..=1.0`，越界钳制）。
    fn set_pan(&mut self, voice: VoiceId, pan: f32);

    /// 当前活跃语音数（诊断用）。
    fn active_voices(&self) -> usize;

    /// 取走自上次调用以来自然结束（或解码失败终止）的语音句柄，供上层归还并发名额。
    ///
    /// 边沿触发：同一语音只上报一次；调用方主动 `stop` 的语音不上报。
    /// 默认实现返回空，适合没有后台播放线程的后端（如 [`SilentBackend`]）。
    fn take_finished(&mut self) -> Vec<VoiceId> {
        Vec::new()
    }
}

/// 无设备降级后端：不产生任何声音，所有调用安全 no-op。
///
/// 用于没有声卡或尚未接入输出后端的平台（如当前 Android）：保持上层调度逻辑
/// 照常运行且行为确定，`play` 如实返回「未接入音频输出」错误，不谎称成功。
#[derive(Clone, Copy, Debug, Default)]
pub struct SilentBackend;

impl AudioBackend for SilentBackend {
    /// 静默后端假定 48 kHz（无真实设备时仅作占位值）。
    fn sample_rate(&self) -> u32 {
        48_000
    }

    /// 不产生任何输出，如实返回错误让调用方知道当前没有音频设备。
    fn play(
        &mut self,
        _source: &AudioSourceId,
        _params: PlaybackParams,
    ) -> Result<VoiceId, AudioError> {
        Err(AudioError::Backend(
            "静默后端：当前平台未接入音频输出".into(),
        ))
    }

    /// 静默后端没有语音，停止是 no-op。
    fn stop(&mut self, _voice: VoiceId) {}

    /// 静默后端没有语音，调整增益是 no-op。
    fn set_gain(&mut self, _voice: VoiceId, _gain: f32) {}

    /// 静默后端没有语音，调整声像是 no-op。
    fn set_pan(&mut self, _voice: VoiceId, _pan: f32) {}

    /// 静默后端恒无活跃语音。
    fn active_voices(&self) -> usize {
        0
    }

    /// 静默后端没有自然结束事件。
    fn take_finished(&mut self) -> Vec<VoiceId> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_backend_is_safe_noop_and_reports_unavailable() {
        let mut backend = SilentBackend;
        assert_eq!(backend.sample_rate(), 48_000);
        assert_eq!(backend.active_voices(), 0);

        let source = AudioSourceId::from("jump");
        let result = backend.play(&source, PlaybackParams::default());
        assert!(matches!(result, Err(AudioError::Backend(_))));
        if let Err(AudioError::Backend(reason)) = result {
            assert!(reason.contains("静默后端"));
        }

        // 未知句柄的停止 / 改增益 / 改声像不得 panic。
        backend.stop(VoiceId::new(7));
        backend.set_gain(VoiceId::new(7), 2.0);
        backend.set_pan(VoiceId::new(7), -9.0);
        assert_eq!(backend.active_voices(), 0);
    }

    #[test]
    fn playback_params_clamp_to_protocol_ranges() {
        let params = PlaybackParams {
            gain: 3.5,
            pan: -2.0,
            looping: true,
            start_secs: -1.0,
            pitch: 0.1,
        }
        .clamped();
        assert_eq!(params.gain, 1.0);
        assert_eq!(params.pan, -1.0);
        assert!(params.looping);
        assert_eq!(params.start_secs, 0.0);
        assert_eq!(params.pitch, 0.25);

        // pitch 上限与 NaN 都回到合法区间。
        let high = PlaybackParams {
            pitch: 99.0,
            ..Default::default()
        }
        .clamped();
        assert_eq!(high.pitch, 4.0);
        let nan = PlaybackParams {
            pitch: f32::NAN,
            ..Default::default()
        }
        .clamped();
        assert_eq!(nan.pitch, 1.0);

        let default = PlaybackParams::default();
        assert_eq!(default.gain, 1.0);
        assert_eq!(default.pan, 0.0);
        assert!(!default.looping);
        assert_eq!(default.start_secs, 0.0);
        assert_eq!(default.pitch, 1.0);
    }
}
