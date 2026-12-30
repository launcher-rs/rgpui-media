//! 录制统一时钟：音频按样本数、视频按墙钟都从这里取时间，保证同一时基。

use std::time::{Duration, Instant};

/// 录制时基：从 `start()` 起算的墙钟，音频/视频都通过它换算时间戳。
pub(crate) struct RecordingClock {
    started: Instant,
    sample_rate: u32,
}

impl RecordingClock {
    /// 创建时钟；`sample_rate` 是音频输出采样率（用于把墙钟换算成样本帧数）。
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            started: Instant::now(),
            sample_rate: sample_rate.max(1),
        }
    }

    /// 从录制起点到现在的时长。
    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// 按墙钟已应写入的音频帧数（以 `sample_rate` 为单位）。
    pub(crate) fn audio_frames(&self) -> u64 {
        (self.started.elapsed().as_secs_f64() * f64::from(self.sample_rate)) as u64
    }

    /// 视频时间戳：换算到 `timebase` 单位的 tick 数。
    pub(crate) fn video_ticks(&self, timebase: u32) -> u64 {
        (self.started.elapsed().as_secs_f64() * f64::from(timebase.max(1))) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_frames_and_video_ticks_follow_wall_clock() {
        let clock = RecordingClock::new(48_000);
        let frames = clock.audio_frames();
        let ticks = clock.video_ticks(90_000);
        // 两次取样几乎同一时刻：两者都应为 0 或很小，且单调不减。
        assert!(clock.audio_frames() >= frames);
        assert!(clock.video_ticks(90_000) >= ticks);
        assert!(clock.elapsed() < Duration::from_secs(1));
    }
}
