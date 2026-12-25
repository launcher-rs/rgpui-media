//! BGM 状态机：循环、淡入淡出与定位的确定性调度。

/// BGM 状态机的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgmPhase {
    /// 停止。
    Stopped,
    /// 淡入中（增益从 0 爬升到满音量）。
    FadingIn,
    /// 稳定播放中。
    Playing,
    /// 淡出中（增益向 0 回落，归零后进入 [`BgmPhase::Stopped`]）。
    FadingOut,
}

/// [`BgmPlayer::advance`] 的输出：本步之后应施加的增益与是否刚停止。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BgmStep {
    /// 当前应施加的线性增益（`0.0..=1.0`）。
    pub gain: f32,
    /// 本步是否从播放 / 淡出进入停止（调用方需要停掉后端语音）。
    pub stopped: bool,
}

/// BGM 播放器：循环、淡入淡出与定位的确定性状态机。
///
/// 不带系统时钟：由调用方按帧或固定步传入 `dt` 推进（[`Self::advance`]），便于
/// 单测与确定性回放。状态机只决定「此刻增益是多少、是否该停声」，不持有解码器；
/// 真实播放由 [`crate::AudioBackend`] 完成——调用方在进入播放 / 停止时 `play` /
/// `stop` 后端语音，并在每步把 `advance` 返回的 `gain` 写进 `set_gain`。
#[derive(Clone, Debug, PartialEq)]
pub struct BgmPlayer {
    phase: BgmPhase,
    looping: bool,
    gain: f32,
    /// 淡入 / 淡出时每秒的增益变化量。
    fade_rate: f32,
    /// 当前播放位置（秒）。
    position: f32,
    /// 可选的音轨时长（秒）；`Some` 时用于循环回绕与非循环自然结束。
    duration: Option<f32>,
}

impl Default for BgmPlayer {
    /// 默认是停止状态的播放器。
    fn default() -> Self {
        Self::new()
    }
}

impl BgmPlayer {
    /// 新建停止状态的 BGM 播放器。
    pub fn new() -> Self {
        Self {
            phase: BgmPhase::Stopped,
            looping: false,
            gain: 0.0,
            fade_rate: 0.0,
            position: 0.0,
            duration: None,
        }
    }

    /// 当前阶段。
    pub fn phase(&self) -> BgmPhase {
        self.phase
    }

    /// 当前应施加的线性增益（`0.0..=1.0`）。
    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// 当前播放位置（秒）。
    pub fn position(&self) -> f32 {
        self.position
    }

    /// 是否循环播放。
    pub fn is_looping(&self) -> bool {
        self.looping
    }

    /// 当前记录的时长（秒）；`None` 表示未知（不自动结束 / 回绕）。
    pub fn duration(&self) -> Option<f32> {
        self.duration
    }

    /// 设置音轨时长（秒）；`<= 0` 视为未知（清空）。
    pub fn set_duration(&mut self, duration: Option<f32>) {
        self.duration = duration.filter(|d| *d > 0.0);
    }

    /// 从头开始播放，可指定是否循环与淡入时长（秒，`<= 0` 表示立即满音量）。
    pub fn play(&mut self, looping: bool, fade_in_secs: f32) {
        self.looping = looping;
        self.position = 0.0;
        if fade_in_secs > 0.0 {
            self.phase = BgmPhase::FadingIn;
            self.gain = 0.0;
            self.fade_rate = 1.0 / fade_in_secs;
        } else {
            self.phase = BgmPhase::Playing;
            self.gain = 1.0;
            self.fade_rate = 0.0;
        }
    }

    /// 停止播放；`fade_out_secs > 0` 时先淡出再停，否则立即停止。
    pub fn stop(&mut self, fade_out_secs: f32) {
        if self.phase == BgmPhase::Stopped {
            return;
        }
        if fade_out_secs > 0.0 && self.gain > 0.0 {
            self.phase = BgmPhase::FadingOut;
            self.fade_rate = self.gain / fade_out_secs;
        } else {
            self.phase = BgmPhase::Stopped;
            self.gain = 0.0;
            self.fade_rate = 0.0;
        }
    }

    /// 设置循环开关（播放中立即生效）。
    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    /// 定位到指定秒数（负数钳制为 0）。
    pub fn seek(&mut self, secs: f32) {
        self.position = secs.max(0.0);
    }

    /// 推进 `dt` 秒，返回本步之后的增益与停止事件。
    ///
    /// 停止状态下调用无副作用；位置走带在淡入 / 淡出期间照常进行；已知时长时
    /// 循环会回绕、非循环到点自动转入停止并置 `stopped = true`。
    pub fn advance(&mut self, dt: f32) -> BgmStep {
        if self.phase == BgmPhase::Stopped || dt <= 0.0 {
            return BgmStep {
                gain: self.gain,
                stopped: false,
            };
        }

        // 先推进位置：淡入 / 淡出期间走带也在继续。
        self.position += dt;
        if let Some(duration) = self.duration
            && self.position >= duration
        {
            if self.looping {
                self.position = self.position.rem_euclid(duration);
            } else {
                // 非循环播放到结尾：直接停止。
                self.phase = BgmPhase::Stopped;
                self.gain = 0.0;
                self.fade_rate = 0.0;
                self.position = duration;
                return BgmStep {
                    gain: 0.0,
                    stopped: true,
                };
            }
        }

        let mut stopped = false;
        match self.phase {
            BgmPhase::FadingIn => {
                self.gain += self.fade_rate * dt;
                if self.gain >= 1.0 {
                    self.gain = 1.0;
                    self.phase = BgmPhase::Playing;
                    self.fade_rate = 0.0;
                }
            }
            BgmPhase::Playing => {}
            BgmPhase::FadingOut => {
                self.gain -= self.fade_rate * dt;
                if self.gain <= 0.0 {
                    self.gain = 0.0;
                    self.phase = BgmPhase::Stopped;
                    self.fade_rate = 0.0;
                    stopped = true;
                }
            }
            BgmPhase::Stopped => {}
        }

        BgmStep {
            gain: self.gain,
            stopped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 浮点接近断言（避免直接比较 `==`）。
    fn assert_near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "期望 {expected}，实际 {actual}"
        );
    }

    #[test]
    fn play_without_fade_starts_at_full_gain() {
        let mut player = BgmPlayer::new();
        assert_eq!(player.phase(), BgmPhase::Stopped);
        assert_eq!(player.gain(), 0.0);

        player.play(false, 0.0);
        assert_eq!(player.phase(), BgmPhase::Playing);
        assert_eq!(player.gain(), 1.0);
        assert_eq!(player.position(), 0.0);

        // 播放中增益保持满音量，位置随步进推进。
        let step = player.advance(0.5);
        assert_eq!(step.gain, 1.0);
        assert!(!step.stopped);
        assert_near(player.position(), 0.5);
    }

    #[test]
    fn fade_in_reaches_full_gain_then_becomes_playing() {
        let mut player = BgmPlayer::new();
        player.play(true, 0.5);
        assert_eq!(player.phase(), BgmPhase::FadingIn);
        assert_eq!(player.gain(), 0.0);

        // 半程 → 增益 0.5，仍在淡入。
        let first = player.advance(0.25);
        assert_near(first.gain, 0.5);
        assert!(!first.stopped);
        assert_eq!(player.phase(), BgmPhase::FadingIn);

        // 走完 → 增益 1.0，进入 Playing。
        let second = player.advance(0.25);
        assert_near(second.gain, 1.0);
        assert_eq!(player.phase(), BgmPhase::Playing);
    }

    #[test]
    fn fade_out_reaches_stopped_and_reports_stopped_once() {
        let mut player = BgmPlayer::new();
        player.play(false, 0.0);
        player.stop(0.25);
        assert_eq!(player.phase(), BgmPhase::FadingOut);

        let step = player.advance(0.25);
        assert!(step.stopped);
        assert_eq!(step.gain, 0.0);
        assert_eq!(player.phase(), BgmPhase::Stopped);

        // 停止后再推进不再报告 stopped。
        let again = player.advance(0.1);
        assert!(!again.stopped);
        assert_eq!(again.gain, 0.0);
    }

    #[test]
    fn stop_without_fade_halts_immediately() {
        let mut player = BgmPlayer::new();
        player.play(false, 0.0);
        player.stop(0.0);
        assert_eq!(player.phase(), BgmPhase::Stopped);
        assert_eq!(player.gain(), 0.0);
    }

    #[test]
    fn looping_wraps_position_at_duration() {
        let mut player = BgmPlayer::new();
        player.set_duration(Some(1.0));
        player.play(true, 0.0);

        let step = player.advance(1.5);
        assert!(!step.stopped);
        assert_eq!(player.phase(), BgmPhase::Playing);
        assert_near(player.position(), 0.5);
    }

    #[test]
    fn non_looping_stops_when_duration_reached() {
        let mut player = BgmPlayer::new();
        player.set_duration(Some(1.0));
        player.play(false, 0.0);

        let first = player.advance(0.5);
        assert!(!first.stopped);
        assert_eq!(player.phase(), BgmPhase::Playing);
        assert_near(player.position(), 0.5);

        let second = player.advance(0.6);
        assert!(second.stopped);
        assert_eq!(second.gain, 0.0);
        assert_eq!(player.phase(), BgmPhase::Stopped);
        assert_near(player.position(), 1.0);
    }

    #[test]
    fn seek_clamps_negative_and_duration_ignores_non_positive() {
        let mut player = BgmPlayer::new();
        player.seek(-5.0);
        assert_eq!(player.position(), 0.0);
        player.seek(2.5);
        assert_eq!(player.position(), 2.5);

        player.set_duration(Some(0.0));
        assert_eq!(player.duration(), None);
        player.set_duration(Some(-3.0));
        assert_eq!(player.duration(), None);
        player.set_duration(Some(4.0));
        assert_eq!(player.duration(), Some(4.0));
    }

    #[test]
    fn stop_from_stopped_is_noop() {
        let mut player = BgmPlayer::new();
        player.stop(0.25);
        assert_eq!(player.phase(), BgmPhase::Stopped);
        assert_eq!(player.gain(), 0.0);
    }
}
