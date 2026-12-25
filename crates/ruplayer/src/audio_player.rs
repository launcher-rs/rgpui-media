//! 音频-only 播放实体：用 `rgpui-audio` 的真实后端驱动单条长语音，并实现
//! [`rgpui_video::Player`]，这样 [`rgpui_video::video_controls`] 可以直接复用
//! 同一套播放/暂停、拖动进度、音量、静音与时间码控制条。

use std::path::Path;
use std::time::Duration;

use rgpui_audio::{AudioBackend, AudioSourceId, CpalRuzoraBackend, PlaybackParams, VoiceId};
use rgpui_video::{Player, SurfaceSource};

/// 播放器心跳查询间隔由宿主 `PlayerApp` 驱动；本实体自身无后台线程。
pub struct AudioPlayer {
    backend: CpalRuzoraBackend,
    source: AudioSourceId,
    voice: Option<VoiceId>,
    duration: Option<Duration>,
    playing: bool,
    ended: bool,
    volume: f32,
    muted: bool,
    scrubbing: bool,
    resume_after_scrub: bool,
}

impl AudioPlayer {
    /// 打开音频文件并立即开始播放；输出设备不可用或解码失败时返回错误。
    ///
    /// `metadata_duration` 是容器探测到的时长，源信息缺时长（例如部分流式容器）时兜底。
    pub fn open(
        path: &Path,
        metadata_duration: Option<Duration>,
        volume: f32,
        muted: bool,
    ) -> Result<Self, String> {
        let backend =
            CpalRuzoraBackend::new().map_err(|error| format!("音频输出不可用: {error}"))?;
        let source = AudioSourceId::from("ruplayer/current");
        backend
            .register_file(source.clone(), path)
            .map_err(|error| format!("打开音频失败: {error}"))?;
        let duration = backend
            .source_info(&source)
            .and_then(|info| info.duration_secs)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
            .or(metadata_duration);
        let mut player = Self {
            backend,
            source,
            voice: None,
            duration,
            playing: false,
            ended: false,
            volume: sanitize_volume(volume),
            muted,
            scrubbing: false,
            resume_after_scrub: false,
        };
        player.start_voice(0.0)?;
        player.playing = true;
        Ok(player)
    }

    /// 宿主心跳轮询：识别自然结束并更新 `playing` 状态。
    pub fn poll(&mut self) {
        if self.playing
            && self
                .voice
                .is_some_and(|voice| self.backend.voice_is_finished(voice))
        {
            self.playing = false;
            self.ended = true;
            self.voice = None;
        }
    }

    /// 当前语音是否已经播完（自然结束或已被混音线程回收）。
    pub fn is_finished(&self) -> bool {
        self.ended
            || self
                .voice
                .is_some_and(|voice| self.backend.voice_is_finished(voice))
    }

    /// 混音线程 / 输出流最近记录的错误（诊断用）。
    pub fn last_error(&self) -> Option<String> {
        self.backend.last_error()
    }

    /// 感知音量到线性增益：与视频音频路径一致，滑块平方映射。
    fn effective_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume * self.volume
        }
    }

    /// 按当前音量 / 静音状态刷新语音增益。
    fn apply_gain(&mut self) {
        if let Some(voice) = self.voice {
            self.backend.set_gain(voice, self.effective_gain());
        }
    }

    /// 从 `start_secs` 启动一条新的流式语音（用于首次播放与自然结束后的重播 / seek）。
    fn start_voice(&mut self, start_secs: f64) -> Result<(), String> {
        let start_secs = if start_secs.is_finite() {
            start_secs.clamp(0.0, f64::from(f32::MAX)) as f32
        } else {
            0.0
        };
        let params = PlaybackParams {
            gain: self.effective_gain(),
            pan: 0.0,
            looping: false,
            start_secs,
        };
        let voice = self
            .backend
            .play(&self.source, params)
            .map_err(|error| format!("启动音频播放失败: {error}"))?;
        self.voice = Some(voice);
        self.ended = false;
        Ok(())
    }

    /// 当前源位置（秒）；已结束时回落到总长。
    fn position_secs(&self) -> f64 {
        if let Some(voice) = self.voice {
            if let Some(position) = self.backend.voice_position(voice) {
                return position;
            }
            if self.backend.voice_is_finished(voice) {
                return self.duration.map_or(0.0, |duration| duration.as_secs_f64());
            }
        }
        if self.ended {
            self.duration.map_or(0.0, |duration| duration.as_secs_f64())
        } else {
            0.0
        }
    }
}

impl Player for AudioPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        None
    }

    fn is_playing(&self) -> bool {
        self.playing
    }

    fn play(&mut self) {
        // 自然播完后混音线程已回收语音槽位，需重新拉起一条语音从头播。
        if self.ended
            || self.voice.is_none()
            || self
                .voice
                .is_some_and(|voice| self.backend.voice_is_finished(voice))
        {
            if self.start_voice(0.0).is_ok() {
                self.playing = true;
            }
            return;
        }
        if let Some(voice) = self.voice {
            self.backend.set_voice_paused(voice, false);
        }
        self.playing = true;
    }

    fn pause(&mut self) {
        if let Some(voice) = self.voice {
            self.backend.set_voice_paused(voice, true);
        }
        self.playing = false;
    }

    fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    fn position(&self) -> Duration {
        Duration::from_secs_f64(self.position_secs().max(0.0))
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn seek(&mut self, to: Duration) {
        let seconds = to.as_secs_f64().max(0.0);
        let seconds = self
            .duration
            .map_or(seconds, |duration| seconds.min(duration.as_secs_f64()));
        self.ended = false;
        let mut sought = false;
        if let Some(voice) = self.voice
            && !self.backend.voice_is_finished(voice)
            && self.backend.seek_voice(voice, seconds)
        {
            // 保持原播放/暂停状态：播放中继续、暂停中停在目标位置。
            self.backend.set_voice_paused(voice, !self.playing);
            sought = true;
        }
        if !sought
            && self.start_voice(seconds).is_ok()
            && let Some(voice) = self.voice
        {
            self.backend.set_voice_paused(voice, !self.playing);
        }
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = sanitize_volume(volume);
        self.apply_gain();
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_gain();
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

    /// 有输出设备且样例存在时，验证音频实体能打开媒体、暂停、定位与恢复。
    #[test]
    fn opens_and_controls_audio_asset_when_output_available() {
        let asset = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/formats/audio_flac.flac");
        if !asset.exists() {
            return;
        }
        let Ok(mut player) = AudioPlayer::open(&asset, None, 0.6, false) else {
            eprintln!("无音频输出设备，跳过 AudioPlayer 集成测试");
            return;
        };
        assert!(player.is_playing());
        assert!(player.duration().is_some());
        player.pause();
        assert!(!player.is_playing());
        player.seek(Duration::from_millis(200));
        assert!(!player.is_playing(), "暂停状态下定位应保持暂停");
        player.play();
        assert!(player.is_playing());
        player.toggle();
        assert!(!player.is_playing());
    }
}
