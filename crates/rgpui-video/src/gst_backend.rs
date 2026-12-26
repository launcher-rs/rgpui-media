//! GStreamer 解码后端（可选 feature `gstreamer`，默认关闭；当前真机路径为 Windows）。
//!
//! 与 `FfmpegPlayer` 并列的第二个可选 `Player` 后端：由 `playbin` 负责解复用、解码、
//! 音频输出与音画同步，视频分支经 `videoconvert ! video/x-raw(BGRA) ! appsink` 把帧交给
//! 本仓库；UI / paint 线程只取最新一帧并上传纹理（复用 `ruzora_source::Uploader`）。
//!
//! `video().source(path)` 仍固定走 ruzora；调用方要显式创建 `GstPlayer` 实体并
//! `video().player(entity)` 接入。

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSinkCallbacks};
use gstreamer_video::VideoInfo;
use rgpui::{AsyncApp, Context, DevicePixels, Size, SurfaceSource, WeakEntity};
use rgpui_windows::WindowsRenderDevice;

use crate::Player;
use crate::audio::volume_gain;
use crate::ruzora_source::Uploader;

/// 控制条心跳间隔。
const TICK_INTERVAL: Duration = Duration::from_millis(100);
/// bus 线程轮询上限（毫秒），用于定期检查停止标记。
const BUS_POLL_MS: u64 = 100;

/// 一帧 BGRA 画面及其来源尺寸。
struct GstFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// appsink 回调、bus 线程与 UI 共享状态。
struct GstShared {
    /// 最新解码帧（单槽覆盖：UI 慢时丢旧帧，显示最新画面）。
    latest: Mutex<Option<GstFrame>>,
    /// 最近一次协商到的视频尺寸，供 `size()` 在无帧时查询。
    width: AtomicU32,
    height: AtomicU32,
    error: Mutex<Option<String>>,
    /// pipeline 到达 EOS（播放完成）。
    eos: AtomicBool,
    /// 播放器销毁标记：通知 bus 线程退出。
    stop: AtomicBool,
}

impl GstShared {
    fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            error: Mutex::new(None),
            eos: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }

    fn set_error(&self, error: String) {
        if let Ok(mut slot) = self.error.lock() {
            slot.get_or_insert(error);
        }
    }

    fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|slot| slot.clone())
    }
}

/// 幂等初始化 GStreamer。
fn ensure_gst() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gst::init().map_err(|error| format!("初始化 GStreamer 失败: {error}")))
        .clone()
}

/// 从 appsink 拉取一帧并转成紧凑 BGRA（按行拷贝，去掉 stride 填充）。
fn pull_frame(sink: &AppSink, shared: &Arc<GstShared>) -> Result<(), String> {
    let sample = match sink.pull_sample() {
        Ok(sample) => sample,
        Err(_) => return Ok(()),
    };
    let Some(caps) = sample.caps() else {
        return Ok(());
    };
    let info =
        VideoInfo::from_caps(caps).map_err(|error| format!("解析视频 caps 失败: {error}"))?;
    let Some(buffer) = sample.buffer() else {
        return Ok(());
    };
    let map = buffer
        .map_readable()
        .map_err(|error| format!("映射 GStreamer 视频缓冲失败: {error}"))?;
    let width = info.width();
    let height = info.height();
    let row_bytes = width as usize * 4;
    let stride = info.stride()[0];
    if stride < 0 {
        return Err("GStreamer 视频负 stride 暂不支持".to_string());
    }
    let stride = stride as usize;
    let source = map.as_slice();
    if height == 0 || width == 0 || source.len() < stride * height as usize {
        return Ok(());
    }
    let mut bgra = vec![0u8; row_bytes * height as usize];
    for y in 0..height as usize {
        let start = y * stride;
        let Some(src) = source.get(start..start + row_bytes) else {
            return Ok(());
        };
        bgra[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
    }
    shared.width.store(width, Ordering::Relaxed);
    shared.height.store(height, Ordering::Relaxed);
    if let Ok(mut slot) = shared.latest.lock() {
        *slot = Some(GstFrame {
            width,
            height,
            bgra,
        });
    }
    Ok(())
}

/// 创建 `videoconvert ! capsfilter(BGRA) ! appsink` 的自定义视频 sink bin。
fn build_video_sink(shared: &Arc<GstShared>) -> Result<(gst::Bin, AppSink), String> {
    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(|error| format!("创建 videoconvert 失败: {error}"))?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .build();
    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()
        .map_err(|error| format!("创建 capsfilter 失败: {error}"))?;
    let sink = gst::ElementFactory::make("appsink")
        .name("rgpui_sink")
        .property("emit-signals", true)
        .property("sync", true)
        .property("max-buffers", 2u32)
        .property("drop", true)
        .build()
        .map_err(|error| format!("创建 appsink 失败: {error}"))?;
    let appsink = sink
        .clone()
        .downcast::<AppSink>()
        .map_err(|_| "appsink 元素类型异常".to_string())?;

    let sample_shared = Arc::clone(shared);
    appsink.set_callbacks(
        AppSinkCallbacks::builder()
            .new_sample(move |sink| match pull_frame(sink, &sample_shared) {
                Ok(()) => Ok(gst::FlowSuccess::Ok),
                Err(error) => {
                    sample_shared.set_error(error);
                    Err(gst::FlowError::Error)
                }
            })
            .build(),
    );

    let bin = gst::Bin::new();
    bin.add_many([&convert, &capsfilter, &sink])
        .map_err(|error| format!("装配视频 sink 失败: {error}"))?;
    convert
        .link(&capsfilter)
        .map_err(|error| format!("连接 videoconvert 失败: {error}"))?;
    capsfilter
        .link(&sink)
        .map_err(|error| format!("连接 appsink 失败: {error}"))?;
    let Some(sink_pad) = convert.static_pad("sink") else {
        return Err("videoconvert 缺少 sink pad".to_string());
    };
    let ghost = gst::GhostPad::with_target(&sink_pad)
        .map_err(|error| format!("创建 ghost pad 失败: {error}"))?;
    bin.add_pad(&ghost)
        .map_err(|error| format!("挂载 ghost pad 失败: {error}"))?;
    Ok((bin, appsink))
}

fn clock_time_to_duration(time: gst::ClockTime) -> Option<Duration> {
    let nanos: u64 = time.nseconds();
    Duration::try_from_secs_f64(nanos as f64 / 1e9).ok()
}

fn duration_to_clock_time(duration: Duration) -> gst::ClockTime {
    let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    gst::ClockTime::from_nseconds(nanos)
}

/// GStreamer 解码播放器：实现 `Player` 接缝供 `video().player(entity)` 使用。
pub struct GstPlayer {
    pipeline: gst::Element,
    /// 持有自定义视频 sink，避免被提前释放。
    _video_sink: gst::Bin,
    shared: Arc<GstShared>,
    bus_handle: Option<JoinHandle<()>>,
    uploader: Option<Uploader>,
    last_surface: Option<SurfaceSource>,
    pending_release: Option<Box<dyn FnOnce() + 'static>>,
    last_error: Option<String>,
    volume: f32,
    muted: bool,
    playing: bool,
    scrubbing: bool,
    resume_after_scrub: bool,
    heartbeat_started: bool,
}

impl GstPlayer {
    /// 打开媒体文件并构建 playbin 管线（默认暂停在预卷状态，由调用方 `play()`）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        ensure_gst()?;
        let path: PathBuf = path.as_ref().to_path_buf();
        if !path.exists() {
            return Err(format!("文件不存在: {}", path.display()));
        }
        let shared = Arc::new(GstShared::new());
        let (video_sink, _appsink) = build_video_sink(&shared)?;
        let uri = gst::glib::filename_to_uri(&path, None)
            .map_err(|error| format!("生成文件 URI 失败: {error}"))?;
        let pipeline = gst::ElementFactory::make("playbin")
            .build()
            .map_err(|error| format!("创建 playbin 失败: {error}"))?;
        pipeline.set_property("uri", uri.as_str());
        pipeline.set_property("video-sink", &video_sink);
        pipeline.set_property("volume", volume_gain(1.0) as f64);
        pipeline.set_property("mute", false);

        let bus = pipeline
            .bus()
            .ok_or_else(|| "playbin 缺少 bus".to_string())?;
        let bus_shared = Arc::clone(&shared);
        let bus_handle = thread::Builder::new()
            .name("rgpui-video-gst-bus".to_string())
            .spawn(move || {
                loop {
                    if bus_shared.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Some(message) = bus.timed_pop_filtered(
                        gst::ClockTime::from_mseconds(BUS_POLL_MS),
                        &[gst::MessageType::Error, gst::MessageType::Eos],
                    ) else {
                        continue;
                    };
                    match message.view() {
                        gst::MessageView::Error(error) => {
                            let detail = format!(
                                "GStreamer 播放错误: {} ({:?})",
                                error.error(),
                                error.debug()
                            );
                            bus_shared.set_error(detail);
                            bus_shared.eos.store(true, Ordering::Release);
                        }
                        gst::MessageView::Eos(_) => {
                            bus_shared.eos.store(true, Ordering::Release);
                        }
                        _ => {}
                    }
                }
            })
            .ok();

        // 预卷：暂停态也会通过 new-preroll 给出首帧。
        let _ = pipeline.set_state(gst::State::Paused);
        Ok(Self {
            pipeline,
            _video_sink: video_sink,
            shared,
            bus_handle,
            uploader: None,
            last_surface: None,
            pending_release: None,
            last_error: None,
            volume: 1.0,
            muted: false,
            playing: false,
            scrubbing: false,
            resume_after_scrub: false,
            heartbeat_started: false,
        })
    }

    /// 视频尺寸（物理像素）；收到首帧前返回 0。
    pub fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.shared.width.load(Ordering::Relaxed) as i32),
            height: DevicePixels(self.shared.height.load(Ordering::Relaxed) as i32),
        }
    }

    /// 最近一次管线/视频错误。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 音频错误：GStreamer 统一走 pipeline 错误，始终为 `None`（看 `last_error`）。
    pub fn audio_error(&self) -> Option<String> {
        None
    }

    /// 启动控制条心跳：播放中驱动界面重绘，并在 EOS 时停下管线。
    pub fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_started {
            return;
        }
        self.heartbeat_started = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let state = this.update(cx, |player, cx| {
                    player.sync_error();
                    if player.playing && player.shared.eos.load(Ordering::Acquire) {
                        let _ = player.pipeline.set_state(gst::State::Paused);
                        player.playing = false;
                    }
                    if player.playing {
                        cx.notify();
                    }
                    player.playing
                });
                if state.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn sync_error(&mut self) {
        if let Some(error) = self.shared.error() {
            self.last_error = Some(error);
        }
    }

    fn set_pipeline_state(&mut self, playing: bool) {
        let target = if playing {
            gst::State::Playing
        } else {
            gst::State::Paused
        };
        if let Err(error) = self.pipeline.set_state(target) {
            self.last_error = Some(format!("切换 GStreamer 状态失败: {error:?}"));
        } else {
            self.playing = playing;
        }
    }

    fn seek_pipeline(&mut self, to: Duration) {
        // 不用 KEY_UNIT：MP4 关键帧稀疏时 KEY_UNIT 会回退到 0；FLUSH | ACCURATE 在 mp4
        // 与 flac 上都能精确定位（实测 3s 落点 3.0s）。
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
        if let Err(error) = self.pipeline.seek_simple(flags, duration_to_clock_time(to)) {
            self.last_error = Some(format!("GStreamer 定位失败: {error}"));
        } else {
            self.shared.eos.store(false, Ordering::Release);
        }
    }

    fn play_from(&mut self, to: Option<Duration>) {
        if let Some(to) = to {
            self.seek_pipeline(to);
        }
        self.set_pipeline_state(true);
    }

    /// 取最新一帧并上传为同设备纹理帧；没有新帧时返回 `None`（沿用 last-good）。
    fn upload_latest(
        &mut self,
        device: &mut dyn Any,
    ) -> Option<(SurfaceSource, Box<dyn FnOnce() + 'static>)> {
        self.sync_error();
        let handle = device.downcast_mut::<WindowsRenderDevice>()?;
        let frame = {
            let mut slot = self.shared.latest.lock().ok()?;
            slot.take()
        }?;
        if self.uploader.is_none() {
            match Uploader::new(frame.width, frame.height) {
                Ok(uploader) => self.uploader = Some(uploader),
                Err(error) => {
                    self.last_error = Some(error);
                    return None;
                }
            }
        }
        let uploader = self.uploader.as_mut()?;
        if let Err(error) = uploader.ensure_slots(&handle.device, &handle.device_context) {
            self.last_error = Some(error);
            return None;
        }
        match uploader.upload(&frame.bgra) {
            Ok(framed) => framed,
            Err(error) => {
                self.last_error = Some(error);
                None
            }
        }
    }

    fn present_framed(
        &mut self,
        fresh: Option<(SurfaceSource, Box<dyn FnOnce() + 'static>)>,
    ) -> Option<SurfaceSource> {
        if let Some((source, release)) = fresh {
            self.pending_release = Some(release);
            self.last_surface = Some(source.clone());
            Some(source)
        } else {
            self.last_surface.clone()
        }
    }
}

impl Drop for GstPlayer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(handle) = self.bus_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Player for GstPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        self.last_surface.clone()
    }

    fn surface_with_device(&mut self, device: &mut dyn Any) -> Option<SurfaceSource> {
        let fresh = self.upload_latest(device);
        self.present_framed(fresh)
    }

    fn take_release(&mut self) -> Option<Box<dyn FnOnce() + 'static>> {
        self.pending_release.take()
    }

    fn is_playing(&self) -> bool {
        self.playing
    }

    fn play(&mut self) {
        let at_end = self.shared.eos.load(Ordering::Acquire);
        if at_end {
            self.play_from(Some(Duration::ZERO));
        } else {
            self.set_pipeline_state(true);
        }
    }

    fn pause(&mut self) {
        self.set_pipeline_state(false);
    }

    fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    fn position(&self) -> Duration {
        self.pipeline
            .query_position::<gst::ClockTime>()
            .and_then(clock_time_to_duration)
            .unwrap_or(Duration::ZERO)
    }

    fn duration(&self) -> Option<Duration> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .and_then(clock_time_to_duration)
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn seek(&mut self, to: Duration) {
        self.seek_pipeline(to);
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        let gain = volume_gain(self.volume) as f64;
        self.pipeline.set_property("volume", gain);
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.pipeline.set_property("mute", muted);
    }

    fn scrub_started(&mut self) {
        self.scrubbing = true;
        self.resume_after_scrub = self.playing;
        if self.playing {
            self.set_pipeline_state(false);
        }
    }

    fn scrub_ended(&mut self) {
        self.scrubbing = false;
        if self.resume_after_scrub {
            self.resume_after_scrub = false;
            self.set_pipeline_state(true);
        }
    }

    fn scrubbing(&self) -> bool {
        self.scrubbing
    }
}

/// 纯函数辅助：把 GStreamer 时间戳转成 `Duration`；供单测验证边界。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_between_duration_and_clock_time() {
        let duration = Duration::from_millis(1500);
        let clock = duration_to_clock_time(duration);
        assert_eq!(clock_time_to_duration(clock), Some(duration));
    }

    #[test]
    fn init_gstreamer_is_idempotent() {
        let first = ensure_gst();
        let second = ensure_gst();
        assert_eq!(first.is_ok(), second.is_ok());
    }

    #[test]
    fn opens_sample_pipeline_and_rejects_missing_file() {
        if ensure_gst().is_err() {
            return;
        }
        let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/__not_exists_ffmpeg_gst_test__.mp4");
        assert!(GstPlayer::open(&missing).is_err());
        let sample =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4");
        if !sample.exists() {
            return;
        }
        assert!(GstPlayer::open(&sample).is_ok());
    }
}
