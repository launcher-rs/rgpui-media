//! 带 transport 的生产者包装器：把任意 [`SurfaceProducer`] 变成可播/暂停/seek 的 [`Player`]。
//!
//! 为什么需要它：`Player` 对 `SurfaceProducer` 有 blanket impl，但那条实现的 transport
//! 全是默认值（「永远在播」、无位置、不可 seek）。真实播放器要响应控制条，就不能直接
//! 实现 `SurfaceProducer`（会撞 blanket impl 的 coherence），而要包一层、自己实现 `Player`：
//! `surface()` 转发给内部生产者，transport 方法由本包装器回答。
//!
//! 位置用墙钟而非帧计数推进——生产者的节拍可能丢帧、暂停、迟到，墙钟才是「播放位置」
//! 的口径（与 [`rgpui::PlaybackClock`] 一致）。播放时一条定时器心跳定期 `notify`，让控制条
//! 跟着走；暂停时心跳停，避免无谓重绘。这里不碰解码、不碰 GPU，纯逻辑可脱离平台单测。

use std::time::{Duration, Instant};

use rgpui::{AsyncApp, Context, SurfaceProducer, SurfaceSource, WeakEntity};
use ruzora_playback::SyncCorrector;

use crate::Player;

/// 一条播放会话的时钟状态，纯数据、可脱离实体单测。
///
/// `elapsed` 是最近一次对时时的播放位置；`anchor` 是那次对时的墙钟时刻。查询 `position`
/// 时用 `elapsed + (now - anchor)`（仅播放中）得到当前位置，避免每帧写回状态。
#[derive(Clone, Debug, PartialEq)]
pub struct Clock {
    /// 对时的播放位置。
    elapsed: Duration,
    /// 对时的墙钟时刻；`None` 表示暂停（不累计）。
    anchor: Option<Instant>,
    /// 播放总长；`None` 表示直播或长度未知。
    duration: Option<Duration>,
    /// seek 是否会生效。
    seekable: bool,
    /// 播放倍率：墙钟增量按此比例换算成播放位置增量。
    rate: f32,
    /// 记录拖动前是否在播，用于拖动结束恢复。
    resume_after_scrub: Option<bool>,
}

impl Clock {
    /// 新建一条时钟。`duration` 为总长（未知传 `None`），`seekable` 决定是否响应 seek。
    pub fn new(duration: Option<Duration>, seekable: bool) -> Self {
        Self {
            elapsed: Duration::ZERO,
            anchor: None,
            duration,
            seekable,
            rate: 1.0,
            resume_after_scrub: None,
        }
    }

    /// 当前播放倍率。
    pub fn rate(&self) -> f32 {
        self.rate
    }

    /// 设置播放倍率（正数，非法值回落 1.0）。播放中先按旧倍率把已走的时间固化，
    /// 避免改倍率时把锚点以来已经过去的时间也按新倍率重算。
    pub fn set_rate(&mut self, now: Instant, rate: f32) {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        if self.anchor.is_some() {
            self.elapsed = self.position_at(now);
            self.anchor = Some(now);
        }
        self.rate = rate;
    }

    /// 当前是否在播。
    pub fn is_playing(&self) -> bool {
        self.anchor.is_some()
    }

    /// 开始/继续播放：以当前位置重新对时。
    pub fn play(&mut self, now: Instant) {
        // 重复 play 时先把上一段累计固化，避免丢失（正常路径由控制条保证只在暂停时调用，
        // 但 Clock 是公开 API，自身应健壮）。
        if self.anchor.is_some() {
            self.elapsed = self.position_at(now);
        }
        // 播到头后从头开始。
        if self
            .duration
            .is_some_and(|duration| self.elapsed >= duration)
        {
            self.elapsed = Duration::ZERO;
        }
        self.anchor = Some(now);
    }

    /// 暂停：把累计的位置固化到 `elapsed`。
    pub fn pause(&mut self, now: Instant) {
        self.elapsed = self.position_at(now);
        self.anchor = None;
    }

    /// 在给定时刻的播放位置。播放中按倍率累加墙钟增量，暂停时返回固化值。
    pub fn position_at(&self, now: Instant) -> Duration {
        match self.anchor {
            Some(anchor) => now
                .checked_duration_since(anchor)
                .map_or(self.elapsed, |delta| {
                    let scaled =
                        Duration::try_from_secs_f64(delta.as_secs_f64() * f64::from(self.rate))
                            .unwrap_or(delta);
                    self.elapsed.saturating_add(scaled)
                }),
            None => self.elapsed,
        }
    }

    /// 总长。
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }

    /// 是否可 seek。
    pub fn is_seekable(&self) -> bool {
        self.seekable
    }

    /// seek 到 `to`（不可 seek 或超过总长时钳制/忽略），返回是否生效。
    pub fn seek(&mut self, now: Instant, to: Duration) -> bool {
        if !self.seekable {
            return false;
        }
        let target = match self.duration {
            Some(duration) => to.min(duration),
            None => to,
        };
        // seek 也是一次对时：位置换成 target，墙钟锚点挪到 now。
        self.elapsed = target;
        if self.anchor.is_some() {
            self.anchor = Some(now);
        }
        true
    }

    /// 拖动开始：记录当时是否在播，然后暂停。返回是否真的暂停了（供心跳决定是否停）。
    pub fn scrub_started(&mut self, now: Instant) -> bool {
        let was_playing = self.is_playing();
        if was_playing {
            self.pause(now);
        }
        // 无论此前是否在播，都记一项：拖动期间一律按暂停处理，避免外部 seek 与拖动打架。
        self.resume_after_scrub = Some(was_playing);
        was_playing
    }

    /// 拖动结束：若在拖动前在播则恢复。返回是否恢复了播放（供心跳决定是否重启）。
    pub fn scrub_ended(&mut self, now: Instant) -> bool {
        match self.resume_after_scrub.take() {
            Some(true) => {
                self.play(now);
                true
            }
            _ => false,
        }
    }

    /// 是否正在拖动。
    pub fn scrubbing(&self) -> bool {
        self.resume_after_scrub.is_some()
    }

    /// 放弃一次拖动状态（显式点击播放/暂停时用，避免迟到的 mouseup 反向恢复）。
    pub fn cancel_scrub(&mut self) {
        self.resume_after_scrub = None;
    }

    /// 心跳对时：把当前累计固化到 `elapsed`，锚点挪到 `now`。
    ///
    /// 播放中由心跳定期调用，使 `position()` 保持 O(1) 且不会累积巨大 delta；
    /// 暂停时调用不会改变位置。
    pub fn rebase(&mut self, now: Instant) {
        if self.anchor.is_some() {
            self.elapsed = self.position_at(now);
            self.anchor = Some(now);
        }
    }

    /// 以音频位置为主时钟校正画面：只挪动画面时钟的锚点，不回拨音频。
    ///
    /// 死区与限幅校正统一由 [`SyncCorrector`] 计算（默认 40ms 死区、250ms 限幅）：
    /// 差值在死区内只做常规 rebase；超出时把画面位置向音频拉近，但单次最多纠正
    /// [`ruzora_playback::DEFAULT_MAX_CORRECTION_SECS`]。画面提前则目标变小（重复上一帧），
    /// 画面落后则目标变大（丢帧追赶）。暂停/拖动期间不纠正，避免与外部 seek 打架。
    pub fn sync_to_audio(&mut self, now: Instant, audio_position: Duration) {
        if !self.is_playing() || self.scrubbing() {
            return;
        }
        let current = self.position_at(now);
        let corrector = SyncCorrector::default_audio();
        let Some(target) =
            corrector.correction(current.as_secs_f64(), audio_position.as_secs_f64())
        else {
            self.rebase(now);
            return;
        };
        let upper = self
            .duration
            .map_or(f64::INFINITY, |duration| duration.as_secs_f64());
        let target = target.max(0.0).min(upper);
        self.elapsed = Duration::try_from_secs_f64(target).unwrap_or(current);
        self.anchor = Some(now);
    }
}

/// 只读音画差快照：画面位置减音频位置（秒），正 = 画面提前，负 = 画面落后。
///
/// 音频不可信（`None`）或任一位置非有限值时返回 `None`。与
/// `ruzora_playback::SyncClock::av_sync_delta_secs` 同口径，供仍由自有时钟推进的
/// `RuzoraPlayer` 复用同一份计算，可逐拍调用做真机量化，不修改任何时钟状态。
pub fn av_sync_delta_secs(
    video_position_secs: f64,
    audio_position_secs: Option<f64>,
) -> Option<f64> {
    let audio = audio_position_secs?;
    (video_position_secs.is_finite() && audio.is_finite()).then_some(video_position_secs - audio)
}

/// 心跳对时的统一入口：有可信音频主时钟时让画面跟随音频（由 `ruzora_playback`
/// 的 [`SyncCorrector`] 做死区与限幅），否则回落墙钟。
///
/// 抽成独立纯函数是为了把「心跳怎么选主时钟」这件事纳入单测——`RuzoraPlayer` 的心跳
/// 绑在 GPU 实体上，没法在无头环境里跑。返回对时后是否在播，供心跳决定是否 notify。
pub fn rebase_to_master(clock: &mut Clock, now: Instant, audio_position: Option<Duration>) -> bool {
    match audio_position {
        Some(position) => clock.sync_to_audio(now, position),
        None => clock.rebase(now),
    }
    clock.is_playing()
}

/// 把任意生产者包成带 transport 的播放器。
///
/// 播放时才起心跳；`tick_interval` 决定控制条位置更新的粒度（默认 100ms）。
/// `duration` 与 `seekable` 由调用方按流的性质给出。
pub struct TransportPlayer<P> {
    producer: P,
    clock: Clock,
    tick_interval: Duration,
    /// 音量（0.0..=1.0）与静音状态。这里只保存状态，音频输出不在此仓库。
    volume: f32,
    muted: bool,
    /// 心跳任务是否已起，避免重复 spawn。暂停只是把 clock 的 anchor 清空，任务仍在跑，
    /// 但每拍发现不在播就直接返回，不 notify。
    heartbeat_started: bool,
}

impl<P: SurfaceProducer + 'static> TransportPlayer<P> {
    /// 包装一个生产者。`tick_interval` 为 `None` 时用 100ms。
    pub fn new(
        producer: P,
        duration: Option<Duration>,
        seekable: bool,
        tick_interval: Option<Duration>,
    ) -> Self {
        Self {
            producer,
            clock: Clock::new(duration, seekable),
            tick_interval: tick_interval.unwrap_or_else(|| Duration::from_millis(100)),
            volume: 1.0,
            muted: false,
            heartbeat_started: false,
        }
    }

    /// 内部生产者（只读访问，便于宿主检查/替换）。
    pub fn producer(&self) -> &P {
        &self.producer
    }

    /// 启动心跳。在实体创建后调用一次；心跳只在该实体还活着、且在播时推进位置并 notify。
    pub fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_started {
            return;
        }
        self.heartbeat_started = true;
        let interval = self.tick_interval;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(interval).await;
                let should_notify = this.update(cx, |player, _| {
                    // 对时：把 anchor 之前累计的时间固化到 elapsed，再把 anchor 挪到 now。
                    // 这样 position() 永远是 O(1)，且 long-lived 播放不会累积巨大 delta。
                    let now = Instant::now();
                    if player.clock.is_playing() {
                        player.clock.elapsed = player.clock.position_at(now);
                        player.clock.anchor = Some(now);
                        if player
                            .clock
                            .duration
                            .is_some_and(|duration| player.clock.elapsed >= duration)
                        {
                            player.clock.elapsed = player.clock.duration.unwrap_or_default();
                            player.clock.anchor = None;
                        }
                        true
                    } else {
                        false
                    }
                });
                match should_notify {
                    Ok(true) => {
                        // 播放中：notify 让控制条位置更新。实体已销毁则退出循环。
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();
    }
}

impl<P: SurfaceProducer + 'static> Player for TransportPlayer<P> {
    fn surface(&mut self) -> Option<SurfaceSource> {
        // 暂停时仍把最后一帧交给视图（生产者自己决定返回什么），视图得以保留画面。
        self.producer.next_frame()
    }

    fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    fn play(&mut self) {
        self.clock.play(Instant::now());
    }

    fn pause(&mut self) {
        self.clock.pause(Instant::now());
    }

    fn toggle(&mut self) {
        let now = Instant::now();
        // 显式按钮操作清掉可能残留的拖动状态：一次 click 不该被迟到的 mouseup 反向恢复。
        self.clock.resume_after_scrub = None;
        if self.clock.is_playing() {
            self.clock.pause(now);
        } else {
            self.clock.play(now);
        }
    }

    fn position(&self) -> Duration {
        self.clock.position_at(Instant::now())
    }

    fn duration(&self) -> Option<Duration> {
        self.clock.duration()
    }

    fn is_seekable(&self) -> bool {
        self.clock.is_seekable()
    }

    fn seek(&mut self, to: Duration) {
        self.clock.seek(Instant::now(), to);
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn playback_rate(&self) -> f32 {
        self.clock.rate()
    }

    fn set_playback_rate(&mut self, rate: f32) {
        self.clock.set_rate(Instant::now(), rate);
    }

    fn scrub_started(&mut self) {
        self.clock.scrub_started(Instant::now());
    }

    fn scrub_ended(&mut self) {
        self.clock.scrub_ended(Instant::now());
    }

    fn scrubbing(&self) -> bool {
        self.clock.scrubbing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用固定起点 + 偏移构造时刻，避免在测试里依赖真实墙钟推进。
    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn clock_stops_when_paused() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        assert!(!clock.is_playing());
        assert_eq!(clock.position_at(at(t0, 500)), Duration::ZERO);

        clock.play(t0);
        assert!(clock.is_playing());
        assert_eq!(clock.position_at(at(t0, 250)), Duration::from_millis(250));

        clock.pause(at(t0, 250));
        assert!(!clock.is_playing());
        // 暂停后墙钟继续走，位置不再增长。
        assert_eq!(clock.position_at(at(t0, 900)), Duration::from_millis(250));
    }

    #[test]
    fn clock_replay_continues_from_paused_position() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.play(t0);
        clock.pause(at(t0, 300));
        clock.play(at(t0, 1000));
        assert_eq!(clock.position_at(at(t0, 1200)), Duration::from_millis(500));
    }

    #[test]
    fn seek_clamps_to_duration_and_requires_seekable() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(5)), false);
        assert!(!clock.seek(t0, Duration::from_secs(2)));
        assert_eq!(clock.position_at(t0), Duration::ZERO);

        let mut clock = Clock::new(Some(Duration::from_secs(5)), true);
        assert!(clock.seek(t0, Duration::from_secs(9)));
        assert_eq!(clock.position_at(t0), Duration::from_secs(5));
        assert!(clock.seek(t0, Duration::from_secs(1)));
        assert_eq!(clock.position_at(t0), Duration::from_secs(1));
    }

    #[test]
    fn scrub_pauses_then_restores_play_state() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        clock.play(t0);

        assert!(clock.scrub_started(at(t0, 100)));
        assert!(!clock.is_playing());
        assert!(clock.scrubbing());
        // 拖动期间的 seek 生效且位置固定。
        assert!(clock.seek(at(t0, 200), Duration::from_secs(3)));
        assert_eq!(clock.position_at(at(t0, 900)), Duration::from_secs(3));

        assert!(clock.scrub_ended(at(t0, 1000)));
        assert!(!clock.scrubbing());
        assert!(clock.is_playing());
        assert_eq!(clock.position_at(at(t0, 1100)), Duration::from_millis(3100));
    }

    #[test]
    fn scrub_started_while_paused_does_not_resume() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        assert!(!clock.scrub_started(t0));
        assert!(!clock.scrub_ended(at(t0, 100)));
        assert!(!clock.is_playing());
    }

    #[test]
    fn play_after_end_restarts_from_zero() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(2)), false);
        clock.play(t0);
        clock.pause(at(t0, 2500));
        assert_eq!(clock.position_at(at(t0, 2500)), Duration::from_millis(2500));
        // 播到头后再次 play 从头开始。
        clock.play(at(t0, 3000));
        assert_eq!(clock.position_at(at(t0, 3000)), Duration::ZERO);
    }

    #[test]
    fn playback_rate_scales_position() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        assert_eq!(clock.rate(), 1.0);
        clock.set_rate(t0, 2.0);
        assert_eq!(clock.rate(), 2.0);
        clock.play(t0);
        assert_eq!(clock.position_at(at(t0, 500)), Duration::from_secs(1));
    }

    #[test]
    fn changing_rate_mid_play_keeps_elapsed_position() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.play(t0);
        // 1x 走 1 秒，再切到 2x 走 1 秒：总共 3 秒，而不是把之前的 1 秒也按 2x 重算。
        clock.set_rate(at(t0, 1000), 2.0);
        assert_eq!(clock.position_at(at(t0, 1000)), Duration::from_secs(1));
        assert_eq!(clock.position_at(at(t0, 2000)), Duration::from_secs(3));
    }

    #[test]
    fn invalid_rate_falls_back_to_normal_speed() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.set_rate(t0, 0.0);
        assert_eq!(clock.rate(), 1.0);
        clock.set_rate(t0, -2.0);
        assert_eq!(clock.rate(), 1.0);
        clock.set_rate(t0, f32::NAN);
        assert_eq!(clock.rate(), 1.0);
    }

    #[test]
    fn audio_sync_deadband_only_rebases_without_jumping() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.play(t0);
        let now = at(t0, 1000);
        // 画面 1.000s、音频 1.020s，20ms 落在死区内：只做常规 rebase。
        clock.sync_to_audio(now, Duration::from_millis(1020));
        assert_eq!(clock.position_at(now), Duration::from_secs(1));
        assert_eq!(clock.position_at(at(t0, 1100)), Duration::from_millis(1100));
    }

    #[test]
    fn audio_sync_pulls_back_when_video_is_ahead() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.play(t0);
        let now = at(t0, 1000);
        // 画面 1.000s、音频 0.700s：差 300ms，单次最多回拉 250ms。
        clock.sync_to_audio(now, Duration::from_millis(700));
        assert_eq!(clock.position_at(now), Duration::from_millis(750));
        assert_eq!(clock.position_at(at(t0, 1100)), Duration::from_millis(850));
    }

    #[test]
    fn audio_sync_catches_up_when_video_is_behind() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        clock.play(t0);
        let now = at(t0, 1000);
        // 画面 1.000s、音频 1.400s：差 400ms，单次最多追赶 250ms。
        clock.sync_to_audio(now, Duration::from_millis(1400));
        assert_eq!(clock.position_at(now), Duration::from_millis(1250));
        assert_eq!(clock.position_at(at(t0, 1100)), Duration::from_millis(1350));
    }

    #[test]
    fn audio_sync_clamps_to_zero_and_duration() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(2)), true);
        clock.play(t0);
        // 音频还在 0，画面 100ms：不能拉成负数。
        clock.sync_to_audio(at(t0, 100), Duration::ZERO);
        assert_eq!(clock.position_at(at(t0, 100)), Duration::ZERO);

        let mut clock = Clock::new(Some(Duration::from_secs(2)), true);
        clock.play(t0);
        // 音频已到 3s，画面 1.9s：追赶后不能超过总长。
        clock.sync_to_audio(at(t0, 1900), Duration::from_secs(3));
        assert_eq!(clock.position_at(at(t0, 1900)), Duration::from_secs(2));
    }

    #[test]
    fn audio_sync_ignores_paused_and_scrubbing_clock() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Some(Duration::from_secs(10)), true);
        // 暂停：位置固定，不跟随音频。
        clock.sync_to_audio(at(t0, 1000), Duration::from_secs(3));
        assert_eq!(clock.position_at(at(t0, 1000)), Duration::ZERO);

        clock.play(t0);
        assert!(clock.scrub_started(at(t0, 1000)));
        // 拖动期间即便外部把 anchor 恢复，也不应被音频拉动。
        clock.anchor = Some(at(t0, 1000));
        let before = clock.position_at(at(t0, 1000));
        clock.sync_to_audio(at(t0, 1000), Duration::from_secs(3));
        assert_eq!(clock.position_at(at(t0, 1000)), before);
    }

    #[test]
    fn heartbeat_falls_back_to_wall_clock_without_audio() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        clock.play(t0);
        // 无音频主时钟：与旧的 rebase 行为完全一致，位置照墙钟走。
        assert!(rebase_to_master(&mut clock, at(t0, 100), None));
        assert_eq!(clock.position_at(at(t0, 200)), Duration::from_millis(200));
    }

    #[test]
    fn heartbeat_follows_audio_and_stops_notify_when_paused() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        clock.play(t0);
        // 画面 1.000s、音频 0.700s：心跳回拉 250ms。
        assert!(rebase_to_master(
            &mut clock,
            at(t0, 1000),
            Some(Duration::from_millis(700))
        ));
        assert_eq!(clock.position_at(at(t0, 1000)), Duration::from_millis(750));

        clock.pause(at(t0, 1100));
        // 暂停后即使音频位置大幅领先也不校正，且心跳不再 notify。
        assert!(!rebase_to_master(
            &mut clock,
            at(t0, 1200),
            Some(Duration::from_secs(5))
        ));
        assert_eq!(clock.position_at(at(t0, 1200)), Duration::from_millis(850));
    }

    #[test]
    fn audio_sync_converges_into_deadband() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        clock.play(t0);
        // 第一拍画面 1.000s、音频 0.700s：回拉 250ms 到 0.750s。
        clock.sync_to_audio(at(t0, 1000), Duration::from_millis(700));
        assert_eq!(clock.position_at(at(t0, 1000)), Duration::from_millis(750));
        // 第二拍画面 0.800s、音频 0.750s：差 50ms，继续小幅回拉。
        clock.sync_to_audio(at(t0, 1050), Duration::from_millis(750));
        assert_eq!(clock.position_at(at(t0, 1050)), Duration::from_millis(750));
        // 第三拍差 20ms 落入死区：只 rebase，画面按墙钟继续走。
        clock.sync_to_audio(at(t0, 1100), Duration::from_millis(780));
        assert_eq!(clock.position_at(at(t0, 1100)), Duration::from_millis(800));
        assert_eq!(clock.position_at(at(t0, 1150)), Duration::from_millis(850));
    }

    #[test]
    fn av_sync_delta_snapshot_is_read_only_and_matches_ruzora_seam() {
        let t0 = Instant::now();
        let mut clock = Clock::new(None, true);
        clock.play(t0);
        let now = at(t0, 1000);
        let video = clock.position_at(now).as_secs_f64();
        // 画面 1.000s、音频 0.800s：快照为 +0.2s（画面提前）。
        let delta = av_sync_delta_secs(video, Some(0.8));
        assert!((delta.unwrap_or_default() - 0.2).abs() < 1e-9);
        assert_eq!(av_sync_delta_secs(video, None), None);
        assert_eq!(av_sync_delta_secs(f64::NAN, Some(0.8)), None);

        // 与 ruzora_playback::SyncClock 的口径一致。
        let mut sync_clock = ruzora_playback::SyncClock::default_audio_master(None, true);
        sync_clock.play(t0);
        let ruzora_delta = sync_clock.av_sync_delta_secs(now, Some(0.8));
        assert!((ruzora_delta.unwrap_or_default() - delta.unwrap_or_default()).abs() < 1e-9);

        // 只读：连续查询不改变时钟位置。
        assert_eq!(clock.position_at(now), Duration::from_millis(1000));
    }
}
