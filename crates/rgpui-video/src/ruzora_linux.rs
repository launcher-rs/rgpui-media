//! ruzora 驱动的播放器（Linux）
//!
//! 与 Windows 版（[`crate::ruzora_source`]）同一接线：ruzora [`VideoSource`] 后台
//! 解码 + [`Clock`] + 控制条 + 心跳；差别只在帧投递——Linux 没有 D3D11，paint 期
//! 借窗口 wgpu 设备建同设备 RGBA 纹理（[`WgpuUploader`]），产出
//! [`SurfaceSource::WgpuTexture`]。Yuv420p 先在 CPU 按容器 `colr` 语义转色
//! （[`yuv420_to_rgba`](crate::color)），因为主仓 Linux 渲染器当前只有单纹理 RGBA
//! 采样路径（NV12 双平面与 dma-buf 零拷贝未接通，见 docs/linux-video-plan.md）。
//!
//! 音频输出：Android 固定走 cpal/AAudio；Linux 取决于 `linux-audio` feature，
//! 未启用时走 [`AudioEngine`] 存根，视频照常播、时钟回落墙钟，`audio_error()`
//! 如实报告未编译音频输出。

use std::time::{Duration, Instant};

use rgpui::{
    AsyncApp, Context, DevicePixels, Size, SurfaceSource, WeakEntity, YuvColorSpace, YuvToRgb,
};
use rgpui_wgpu::WgpuRenderDevice;
use ruzora_playback::{
    MediaTrackInfo, MediaTracks, PlaylistEntry, SubtitlePlaylist, SubtitleSource, VideoSource,
    discover_external_subtitles,
};

use crate::audio_engine::{AudioEngine, AudioOutputDevice};
use crate::color::{color_space_from_source, yuv420_to_rgba};
use crate::decode::{DecodeWorker, DecodedFrame};
use crate::wgpu_uploader::WgpuUploader;
use crate::{Clock, Player, av_sync_delta_secs as sync_delta_secs, rebase_to_master};

/// 控制条心跳间隔。
const TICK_INTERVAL: Duration = Duration::from_millis(100);

/// 一帧的归还动作：交给主仓 `Window::release_surface_after_present`，隔一个呈现周期执行。
type FrameRelease = Box<dyn FnOnce() + 'static>;

/// 一个真实视频的播放会话（Linux）：ruzora 解码 + 时钟 + 同设备 wgpu 纹理上传。
pub struct RuzoraPlayer {
    /// 视频尺寸（物理像素），建上传器与对外 `size()` 用；解码器已移入 `decoder`。
    width: u32,
    height: u32,
    /// 逐帧色彩语义，来自容器 `colr` 盒（缺失时回退 BT.709）。保留用于观测与
    /// 未来 dma-buf 路径逐帧声明。
    #[allow(dead_code)]
    color_space: YuvColorSpace,
    /// 预推导的 YUV→RGB 线性系数（矩阵 + 范围折入），CPU 转色逐帧复用。
    to_rgb: YuvToRgb,
    /// 独占 `VideoSource` 的后台解码线程；UI 侧只写控制状态、取当前帧。
    decoder: DecodeWorker,
    clock: Clock,
    /// 同设备 RGBA 纹理上传器（CPU 转色后上传）。
    uploader: WgpuUploader,
    /// 最近一次呈现的帧。暂停或等下一帧时沿用它，避免画面消失。
    last_surface: Option<SurfaceSource>,
    /// 本帧上传产生的归还闭包，由 paint 取走挂到主仓 present 延迟队列。
    pending_release: Option<FrameRelease>,
    /// 音量（0.0..=1.0）与静音状态，与音频引擎共享。
    volume: f32,
    muted: bool,
    /// 音频输出引擎；无音频轨、无声卡或未编译音频时内部记错，视频照常播。
    audio: AudioEngine,
    /// 内嵌/外挂字幕播放列表；没有字幕时为空。
    subtitles: SubtitlePlaylist,
    /// 可选音频轨清单（打开时从媒体清单读取，含语言/编码/声道信息）。
    audio_tracks: Vec<MediaTrackInfo>,
    /// 当前音轨在清单中的下标。
    audio_track_index: usize,
    heartbeat_started: bool,
    /// 最近一次上传错误，供宿主观测（解码错误由 `decoder` 在取帧时合并进来）。
    last_error: Option<String>,
}

impl RuzoraPlayer {
    /// 打开一个 MP4 文件。解码器由 ruzora 按视频轨编码自动选择。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let source = VideoSource::open(path).map_err(|error| error.to_string())?;
        // 字幕加载失败不影响播放：内嵌轨全部进列表，再追加同名外挂字幕。
        let mut subtitles = SubtitleSource::open(path)
            .ok()
            .and_then(|source| SubtitlePlaylist::from_source(&source).ok())
            .unwrap_or_default();
        for external in discover_external_subtitles(path) {
            let _ = subtitles.push_external(external);
        }
        // 音轨清单保留完整描述（语言/编码/声道），供选轨 UI 展示；读取失败时退化为不可切换。
        let audio_tracks: Vec<MediaTrackInfo> = MediaTracks::open(path)
            .map(|tracks| tracks.audio_tracks().cloned().collect())
            .unwrap_or_default();
        Self::from_source(source, AudioEngine::start(path), subtitles, audio_tracks)
    }

    /// 从网络 URI（HLS）打开；网络来源暂不做字幕与多轨枚举。
    pub fn open_uri(uri: &str) -> Result<Self, String> {
        let source = VideoSource::open_uri(uri).map_err(|error| error.to_string())?;
        Self::from_source(
            source,
            AudioEngine::start_uri(uri),
            SubtitlePlaylist::default(),
            Vec::new(),
        )
    }

    /// 用已打开的源与音频引擎构造播放器。
    fn from_source(
        source: VideoSource,
        audio: AudioEngine,
        subtitles: SubtitlePlaylist,
        audio_tracks: Vec<MediaTrackInfo>,
    ) -> Result<Self, String> {
        let width = source.width();
        let height = source.height();
        // 色彩元数据在 source 移入解码线程前取走；缺失时统一回退 BT.709 limited。
        let color_space = color_space_from_source(
            source.color_space(),
            source.color_range(),
            source.color_transfer(),
        );
        let to_rgb = color_space.to_rgb();
        let uploader = WgpuUploader::new(width, height)?;
        let clock = Clock::new(
            source
                .duration()
                .map(|secs| Duration::try_from_secs_f64(secs.max(0.0)).unwrap_or_default()),
            true,
        );
        // 解码器独占 source；RuzoraPlayer 只留下解码句柄与上传器。
        let decoder = DecodeWorker::new(source);
        Ok(Self {
            width,
            height,
            color_space,
            to_rgb,
            decoder,
            clock,
            uploader,
            last_surface: None,
            pending_release: None,
            volume: 1.0,
            muted: false,
            audio,
            subtitles,
            audio_tracks,
            audio_track_index: 0,
            heartbeat_started: false,
            last_error: None,
        })
    }

    /// 当前时刻应显示的字幕文本；无字幕或字幕未启用时返回 `None`。
    pub fn subtitle_text(&self) -> Option<String> {
        self.subtitles
            .text_at(self.clock.position_at(Instant::now()).as_secs_f64())
    }

    /// 字幕时间偏移（毫秒）：正值让字幕延后，切换轨后保持。
    pub fn set_subtitle_offset_ms(&mut self, offset_ms: i64) {
        self.subtitles.set_offset_ms(offset_ms);
    }

    /// 开关字幕显示。
    pub fn set_subtitles_enabled(&mut self, enabled: bool) {
        self.subtitles.set_enabled(enabled);
    }

    /// 切换字幕开关。
    pub fn toggle_subtitles(&mut self) {
        self.subtitles.toggle();
    }

    /// 下一条字幕轨（循环）。
    pub fn next_subtitle_track(&mut self) {
        self.subtitles.next();
    }

    /// 上一条字幕轨（循环）。
    pub fn previous_subtitle_track(&mut self) {
        self.subtitles.previous();
    }

    /// 可选字幕轨数量（内嵌 + 外挂）。
    pub fn subtitle_track_count(&self) -> usize {
        self.subtitles.len()
    }

    /// 当前字幕轨的条目数（UI 判断是否有字幕可显示）。
    pub fn subtitle_cue_count(&self) -> usize {
        self.subtitles
            .current()
            .map(|entry| entry.track.len())
            .unwrap_or(0)
    }

    /// 可选字幕轨条目（内嵌 + 外挂，按列表顺序）。
    pub fn subtitle_tracks(&self) -> &[PlaylistEntry] {
        self.subtitles.entries()
    }

    /// 当前字幕轨在列表中的下标。
    pub fn current_subtitle_track(&self) -> usize {
        self.subtitles.current_index()
    }

    /// 按列表下标选择字幕轨；越界时保持原选择（由 ruzora 状态机处理）。
    pub fn set_subtitle_track(&mut self, index: usize) {
        self.subtitles.set_current(index);
    }

    /// 字幕当前是否启用显示。
    pub fn subtitles_enabled(&self) -> bool {
        self.subtitles.is_enabled()
    }

    /// 可选音频轨清单（语言、编码、声道等，供选轨 UI 展示）。
    pub fn audio_tracks(&self) -> &[MediaTrackInfo] {
        &self.audio_tracks
    }

    /// 当前音轨在清单中的下标；没有音频轨时返回 `None`。
    pub fn current_audio_track_index(&self) -> Option<usize> {
        (!self.audio_tracks.is_empty()).then_some(self.audio_track_index)
    }

    /// 可切换的音轨数量。
    pub fn audio_track_count(&self) -> usize {
        self.audio_tracks.len()
    }

    /// 当前请求的音轨 ID；`None` 表示容器默认轨。
    pub fn current_audio_track(&self) -> Option<u32> {
        self.audio.audio_track()
    }

    /// 切到下一条音轨（循环）；跳过缺少容器 ID 的轨道，音频线程保留当前播放位置。
    pub fn next_audio_track(&mut self) {
        let len = self.audio_tracks.len();
        if len == 0 {
            return;
        }
        for offset in 1..=len {
            let index = (self.audio_track_index + offset) % len;
            if let Some(id) = self.audio_tracks[index].track_id {
                self.audio_track_index = index;
                self.audio.set_audio_track(Some(id));
                return;
            }
        }
    }

    /// 按清单下标选择音轨；越界或缺少容器 ID 时返回 `false` 并保持原选择。
    pub fn set_audio_track_index(&mut self, index: usize) -> bool {
        let Some(track) = self.audio_tracks.get(index) else {
            return false;
        };
        let Some(id) = track.track_id else {
            return false;
        };
        self.audio_track_index = index;
        self.audio.set_audio_track(Some(id));
        true
    }

    /// 选择音轨；`None` 回到容器默认轨。
    pub fn set_audio_track(&mut self, track_id: Option<u32>) {
        if let Some(id) = track_id
            && let Some(index) = self
                .audio_tracks
                .iter()
                .position(|track| track.track_id == Some(id))
        {
            self.audio_track_index = index;
        }
        self.audio.set_audio_track(track_id);
    }

    /// 最近一次解码/上传错误。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 音频侧错误（没有音频轨、没有输出设备、未编译音频输出等）。
    /// 音频失败不影响视频播放，只是没有声音。
    pub fn audio_error(&self) -> Option<String> {
        self.audio.last_error()
    }

    /// 音频主时钟在源时间轴上的位置；无音轨/无声卡/未编译音频时返回 `None`。
    pub fn audio_playback_position(&self) -> Option<Duration> {
        self.audio.playback_position()
    }

    /// 画面位置减音频位置（秒）：正 = 画面提前，负 = 画面落后。
    pub fn av_sync_delta_secs(&self) -> Option<f64> {
        let video = self.clock.position_at(Instant::now()).as_secs_f64();
        sync_delta_secs(
            video,
            self.audio
                .playback_position()
                .map(|position| position.as_secs_f64()),
        )
    }

    /// 当前可用音频输出设备；未编译音频输出时为空列表。
    pub fn audio_output_devices() -> Vec<AudioOutputDevice> {
        AudioEngine::output_devices()
    }

    /// 按稳定 ID 切换输出设备（未编译音频时为 no-op）。
    pub fn set_audio_output_device_id(&self, id: &str) {
        self.audio.set_output_device_id(Some(id.to_string()));
    }

    /// 回到宿主默认输出设备。
    pub fn set_default_audio_output_device(&self) {
        self.audio.set_output_device_id(None);
    }

    /// 当前请求的稳定设备 ID；`None` 表示宿主默认设备。
    pub fn audio_output_device_id(&self) -> Option<String> {
        self.audio.output_device_id()
    }

    /// 视频尺寸（物理像素）。
    pub fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.width as i32),
            height: DevicePixels(self.height as i32),
        }
    }

    /// 启动控制条心跳。
    pub fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_started {
            return;
        }
        self.heartbeat_started = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let playing = this.update(cx, |player, _| {
                    let now = Instant::now();
                    // 播到总长就停住，控制条不会一直显示「播放中」。
                    if player
                        .clock
                        .duration()
                        .is_some_and(|duration| player.clock.position_at(now) >= duration)
                    {
                        player.clock.pause(now);
                        player.audio.set_playing(false);
                        player.decoder.set_playing(false);
                    }
                    // 音频是主时钟：有可信位置时只挪动画面，不回拨音频；
                    // 无音轨/无声卡/未编译音频则回落墙钟。
                    rebase_to_master(&mut player.clock, now, player.audio.playback_position())
                });
                match playing {
                    Ok(true) => {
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

    /// 把解码帧转成 RGBA 字节：Yuv420p（ruzora 的实际输出）走自带 `colr` 矩阵的
    /// CPU 转色；其余格式交给 ruzora 的 `to_rgba`（其默认色彩可能不精确，属降级）。
    fn to_rgba_data(&self, data: &[u8], format: ruzora_video::PixelFormat) -> Option<Vec<u8>> {
        if format == ruzora_video::PixelFormat::Yuv420p {
            return yuv420_to_rgba(data, self.width, self.height, &self.to_rgb);
        }
        let frame =
            ruzora_video::VideoFrame::from_data(self.width, self.height, format, data.to_vec());
        let rgba = frame.to_rgba()?;
        if rgba.width != self.width || rgba.height != self.height {
            return None;
        }
        Some(rgba.data)
    }

    /// 开始或恢复播放。播到结尾后再播时把解码器也拉回起点（语义同 Windows 版）。
    fn resume(&mut self, now: Instant) {
        let at_end = self
            .clock
            .duration()
            .is_some_and(|duration| self.clock.position_at(now) >= duration);
        if self.decoder.is_eof() || at_end {
            self.decoder.seek(0.0);
            self.audio.seek(0.0);
        }
        self.clock.play(now);
        self.audio.set_playing(true);
        self.decoder.set_playing(true);
    }

    /// 取一帧当前应显示的画面，连同它的归还闭包。返回 `None` 表示沿用上一帧。
    ///
    /// 上传需要 paint 期借到的队列（`queue`），因此只在 `surface_with_device`
    /// 路径调用；解码错误合并到 `last_error`，画面不因此中断。
    fn frame_for_now(
        &mut self,
        queue: &wgpu::Queue,
        now: Duration,
    ) -> Option<(SurfaceSource, FrameRelease)> {
        if let Some(error) = self.decoder.take_error() {
            self.last_error = Some(error);
        }
        let DecodedFrame {
            data, format, pts, ..
        } = self.decoder.frame_for(now.as_secs_f64())?;
        // 防御：解码线程产出的帧 pts 若意外晚于当前时刻，本帧不显示。
        if Duration::try_from_secs_f64(pts).unwrap_or_default() > now {
            return None;
        }
        let uploaded = match self.to_rgba_data(&data, format) {
            Some(rgba) => self.uploader.upload(queue, &rgba),
            None => Err("解码帧无法转换为 RGBA".to_string()),
        };
        match uploaded {
            // Ok(None) = 帧池在途已满，沿用 last-good；不产生归还闭包。
            Ok(framed) => framed,
            Err(error) => {
                self.last_error = Some(error);
                None
            }
        }
    }

    /// 把带归还闭包的新帧存入缓存；语义同 Windows 版 `present_framed`。
    fn present_framed(
        &mut self,
        fresh: Option<(SurfaceSource, FrameRelease)>,
    ) -> Option<SurfaceSource> {
        let (source, release) = match fresh {
            Some((source, release)) => (Some(source), Some(release)),
            None => (None, None),
        };
        if let Some(release) = release {
            self.pending_release = Some(release);
        }
        present(&mut self.last_surface, source)
    }
}

/// 有新帧就更新缓存并呈现；没有就沿用缓存里的上一帧。
fn present(
    cached: &mut Option<SurfaceSource>,
    fresh: Option<SurfaceSource>,
) -> Option<SurfaceSource> {
    match fresh {
        Some(source) => {
            *cached = Some(source.clone());
            Some(source)
        }
        None => cached.clone(),
    }
}

impl Player for RuzoraPlayer {
    /// 没有设备句柄时不能上传（纹理必须建在窗口设备上），沿用已缓存帧。
    /// 真实取帧走 [`Self::surface_with_device`]（`BorrowedDeviceFrame` 的 paint 路径）。
    fn surface(&mut self) -> Option<SurfaceSource> {
        self.last_surface.clone()
    }

    fn surface_with_device(&mut self, device: &mut dyn std::any::Any) -> Option<SurfaceSource> {
        let Some(handle) = device.downcast_mut::<WgpuRenderDevice>() else {
            return self.last_surface.clone();
        };
        // 纹理必须属于当前借出的设备；换设备时上传器整批重建。
        if let Err(error) = self.uploader.ensure_slots(&handle.device) {
            self.last_error = Some(error);
            return self.last_surface.clone();
        }
        let fresh = if self.clock.is_playing() {
            self.frame_for_now(&handle.queue, self.clock.position_at(Instant::now()))
        } else {
            None
        };
        self.present_framed(fresh)
    }

    fn take_release(&mut self) -> Option<FrameRelease> {
        self.pending_release.take()
    }

    fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    fn play(&mut self) {
        self.resume(Instant::now());
    }

    fn pause(&mut self) {
        self.clock.pause(Instant::now());
        self.audio.set_playing(false);
        self.decoder.set_playing(false);
    }

    fn toggle(&mut self) {
        let now = Instant::now();
        self.clock.cancel_scrub();
        if self.clock.is_playing() {
            self.clock.pause(now);
            self.audio.set_playing(false);
            self.decoder.set_playing(false);
        } else {
            self.resume(now);
        }
    }

    fn position(&self) -> Duration {
        self.clock.position_at(Instant::now())
    }

    fn subtitle_text(&self) -> Option<String> {
        // 显式调用固有方法，避免与 trait 方法同名时产生歧义
        RuzoraPlayer::subtitle_text(self)
    }

    fn toggle_subtitles(&mut self) {
        RuzoraPlayer::toggle_subtitles(self);
    }

    fn next_subtitle_track(&mut self) {
        RuzoraPlayer::next_subtitle_track(self);
    }

    fn next_audio_track(&mut self) {
        RuzoraPlayer::next_audio_track(self);
    }

    fn duration(&self) -> Option<Duration> {
        self.clock.duration()
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn seek(&mut self, to: Duration) {
        let now = Instant::now();
        self.clock.seek(now, to);
        // 用时钟钳制后的位置，音视频与解码三者对齐到同一目标。
        let target = self.clock.position_at(now);
        self.decoder.seek(target.as_secs_f64());
        self.audio.seek(target.as_secs_f64());
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.audio.set_volume(self.volume);
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.audio.set_muted(muted);
    }

    fn playback_rate(&self) -> f32 {
        self.clock.rate()
    }

    fn set_playback_rate(&mut self, rate: f32) {
        self.clock.set_rate(Instant::now(), rate);
        self.audio.set_rate(self.clock.rate());
    }

    fn scrub_started(&mut self) {
        self.clock.scrub_started(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
        self.decoder.set_playing(self.clock.is_playing());
    }

    fn scrub_ended(&mut self) {
        self.clock.scrub_ended(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
        self.decoder.set_playing(self.clock.is_playing());
    }

    fn scrubbing(&self) -> bool {
        self.clock.scrubbing()
    }
}

#[cfg(test)]
mod tests {
    use super::present;
    use crate::color::yuv420_to_rgba;

    /// `present` 缓存语义：没有新帧时沿用上一帧而不是清空。
    #[test]
    fn present_keeps_last_frame() {
        use rgpui::{DevicePixels, Size, SurfaceFormatKind, SurfaceSource, WgpuTextureFrame};
        use std::sync::Arc;
        let frame = SurfaceSource::WgpuTexture(
            WgpuTextureFrame::new(
                Arc::new(7u8) as Arc<dyn std::any::Any + Send + Sync>,
                Size {
                    width: DevicePixels(2),
                    height: DevicePixels(2),
                },
            )
            .with_format_kind(SurfaceFormatKind::Rgba8),
        );
        let mut cached = None;
        let first = present(&mut cached, Some(frame));
        assert!(first.is_some());
        let kept = present(&mut cached, None);
        assert!(kept.is_some(), "无新帧必须沿用缓存而不是画空盒子");
    }

    /// CPU 转色路径的输入布局要和 ruzora 的 Yuv420p 平面对齐（2x2 黑帧不越界）。
    #[test]
    fn to_rgba_path_accepts_ruzora_plane_layout() {
        // 2x2：Y 4 字节 + U 1 + V 1。
        let mut data = vec![16u8; 4];
        data.extend_from_slice(&[128, 128]);
        let color = crate::color::color_space_from_source(None, None, None);
        let rgba = yuv420_to_rgba(&data, 2, 2, &color.to_rgb());
        assert!(rgba.is_some_and(|pixels| pixels.len() == 16));
    }
}
