//! 音频-only 文件播放器：实现 [`Player`]，可直接挂 [`video_controls`](crate::video_controls)
//! 控制条试听录音（`.wav` / `.opus` / `.flac` / `.mp3` 等），也可由宿主自定义 UI。
//!
//! 解码与输出复用 [`AudioEngine`](crate::audio_engine)（`ruzora-audio` + cpal），
//! 本模块只做播放状态机与 `Player` 接线。

use std::path::Path;
use std::time::Duration;

use crate::Player;
use crate::audio_engine::AudioEngine;

/// 音频文件播放器（单文件试听）。
///
/// # 示例
///
/// ```ignore
/// use rgpui_video::{AudioFilePlayer, Player, video_controls};
///
/// let player = AudioFilePlayer::open(std::path::Path::new("recording.opus"))?;
/// // 直接挂现成控制条（播放/暂停、进度、音量、静音）
/// let controls = video_controls(cx.new(|_| player));
/// ```
pub struct AudioFilePlayer {
    engine: AudioEngine,
    duration: Option<Duration>,
    playing: bool,
    volume: f32,
    muted: bool,
    rate: f32,
    looping: bool,
    scrubbing: bool,
    resume_after_scrub: bool,
}

impl AudioFilePlayer {
    /// 打开音频文件并立即开始播放。
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_settings(path, 1.0, false)
    }

    /// 打开音频文件，指定初始音量与静音状态。
    pub fn open_with_settings(path: &Path, volume: f32, muted: bool) -> Result<Self, String> {
        if !path.is_file() {
            return Err(format!("音频文件不存在: {}", path.display()));
        }
        let engine = AudioEngine::start(path);
        // 时长：容器元数据优先，WAV 等纯音频文件退回音频源探测。
        let mut duration = crate::probe_metadata(path)
            .ok()
            .and_then(|meta| meta.duration_secs)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        if duration.is_none() {
            duration = ruzora_audio::AudioSource::open(path)
                .ok()
                .and_then(|source| source.duration())
                .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        }
        let mut player = Self {
            engine,
            duration,
            playing: false,
            volume: 1.0,
            muted: false,
            rate: 1.0,
            looping: false,
            scrubbing: false,
            resume_after_scrub: false,
        };
        player.set_volume(volume);
        player.set_muted(muted);
        player.play();
        Ok(player)
    }

    /// 是否循环播放（试听片段时常用）。
    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    /// 当前是否循环播放。
    pub fn is_looping(&self) -> bool {
        self.looping
    }

    /// 音频线程最近记录的错误（设备不可用 / 解码失败）。
    pub fn last_error(&self) -> Option<String> {
        self.engine.last_error()
    }

    /// 是否已自然播完（循环模式下不视为结束）。
    pub fn is_finished(&self) -> bool {
        !self.looping && self.engine.has_ended()
    }
}

impl Player for AudioFilePlayer {
    fn surface(&mut self) -> Option<crate::SurfaceSource> {
        None
    }

    fn is_playing(&self) -> bool {
        self.playing
    }

    fn play(&mut self) {
        self.engine.set_playing(true);
        self.playing = true;
    }

    fn pause(&mut self) {
        self.engine.set_playing(false);
        self.playing = false;
    }

    fn position(&self) -> Duration {
        // 播完且开启循环时从头再来（控制条每帧轮询 position，足以兜住）。
        if self.looping && self.engine.has_ended() {
            self.engine.seek(0.0);
            return Duration::ZERO;
        }
        self.engine.playback_position().unwrap_or(Duration::ZERO)
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn seek(&mut self, to: Duration) {
        let secs = to.as_secs_f64().max(0.0);
        let secs = self
            .duration
            .map_or(secs, |duration| secs.min(duration.as_secs_f64()));
        self.engine.seek(secs);
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = sanitize_volume(volume);
        self.engine.set_volume(self.volume);
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.engine.set_muted(muted);
    }

    fn playback_rate(&self) -> f32 {
        self.rate
    }

    fn set_playback_rate(&mut self, rate: f32) {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.rate = rate;
        self.engine.set_rate(rate);
    }

    fn scrub_started(&mut self) {
        if self.scrubbing {
            return;
        }
        self.scrubbing = true;
        self.resume_after_scrub = self.playing;
        if self.playing {
            self.pause();
        }
    }

    fn scrub_ended(&mut self) {
        if !self.scrubbing {
            return;
        }
        self.scrubbing = false;
        if self.resume_after_scrub {
            self.play();
        }
        self.resume_after_scrub = false;
    }

    fn scrubbing(&self) -> bool {
        self.scrubbing
    }
}

/// 非法音量（NaN / 越界）统一钳到 `0.0..=1.0`。
fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_invalid_volume() {
        assert_eq!(sanitize_volume(0.5), 0.5);
        assert_eq!(sanitize_volume(-1.0), 0.0);
        assert_eq!(sanitize_volume(2.0), 1.0);
        assert_eq!(sanitize_volume(f32::NAN), 1.0);
    }

    #[test]
    fn open_missing_file_returns_error() {
        let result = AudioFilePlayer::open(Path::new("/nonexistent/recording.opus"));
        assert!(result.is_err());
    }

    /// 有音频输出设备且样例存在时，验证 wav/opus 打开、定位、循环与恢复。
    #[test]
    fn opens_and_controls_audio_files_when_output_available() {
        let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/formats");
        for name in ["audio_pcm.wav", "audio_opus.opus"] {
            let asset = base.join(name);
            if !asset.exists() {
                continue;
            }
            let Ok(mut player) = AudioFilePlayer::open_with_settings(&asset, 0.6, false) else {
                eprintln!("无音频输出设备，跳过 {name}");
                continue;
            };
            assert!(player.is_playing(), "{name} 应处于播放中");
            assert!(player.duration().is_some(), "{name} 应有 duration");
            player.pause();
            assert!(!player.is_playing());
            player.seek(Duration::from_millis(200));
            assert!(!player.is_playing(), "暂停状态下 seek 应保持暂停");
            player.set_looping(true);
            assert!(player.is_looping());
            player.play();
            assert!(player.is_playing());
            player.toggle();
            assert!(!player.is_playing());
        }
    }
}
