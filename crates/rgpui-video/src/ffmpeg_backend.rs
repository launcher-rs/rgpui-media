//! FFmpeg 解码后端（可选 feature `ffmpeg`，默认关闭；当前真机路径为 Windows）。
//!
//! 定位：给 ruzora 尚未覆盖的容器/编码提供可替换的 [`Player`] 后端，由调用方显式
//! 用 `video().player(entity)` 接入；`video().source(path)` 仍固定走 ruzora。
//!
//! 线程模型与 `RuzoraPlayer` 对齐：
//! - 后台视频线程独占 `AVFormatContext`/解码器/swscale，解出 BGRA 帧放进有界队列；
//! - 后台音频线程独占另一份输入上下文 + swresample，重采样为 f32 交错样本填环形缓冲；
//! - cpal 回调只从环形缓冲取样本，按感知音量平方曲线与静音缩放；
//! - UI / paint 线程只按当前时钟取最新可显示帧并上传纹理，不碰解码器。
//!
//! 帧上传复用 `ruzora_source::Uploader`（同设备 D3D11 纹理 + 帧池租约）。

use std::any::Any;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use ffmpeg::software::resampling;
use ffmpeg::software::scaling;
use ffmpeg_next as ffmpeg;
use rgpui::{AsyncApp, Context, DevicePixels, Size, SurfaceSource, WeakEntity};
use rgpui_windows::WindowsRenderDevice;

use crate::audio::volume_gain;
use crate::ruzora_source::Uploader;
use crate::{Clock, Player, av_sync_delta_secs as sync_delta_secs, rebase_to_master};

/// 视频帧队列容量：3 帧，约等于 RuzoraPlayer 的 6 帧队列在内存上的折中
/// （BGRA 帧比 ruzora 的紧凑平面帧更大，4K 下不宜堆太多）。
const FRAME_QUEUE_CAP: usize = 3;
/// 控制条心跳间隔。
const TICK_INTERVAL: Duration = Duration::from_millis(100);
/// 音频解码线程轮询间隔。
const AUDIO_POLL: Duration = Duration::from_millis(5);
/// 视频解码线程在队列满/播完时的等待上限（用于定期检查停止与 seek）。
const VIDEO_WAIT: Duration = Duration::from_millis(20);
/// 音频环形缓冲目标时长（秒）。
const AUDIO_BUFFER_SECS: f64 = 0.4;
/// FFmpeg 的 AV_TIME_BASE（微秒）。
const AV_TIME_BASE: f64 = 1_000_000.0;

/// 一帧 Bgra 画面及其显示时间。
struct VideoFrame {
    pts: f64,
    bgra: Vec<u8>,
    epoch: u64,
}

/// 视频线程与 UI 共享状态。
struct VideoShared {
    queue: Mutex<VecDeque<VideoFrame>>,
    /// 队列腾出空位 / 收到 seek / 停止时的唤醒。
    ready: Condvar,
    stop: AtomicBool,
    /// seek 代次：UI 每次 seek 自增，旧代次的迟到帧会被丢弃。
    epoch: AtomicU64,
    /// seek 目标（毫秒）。
    seek_ms: AtomicU64,
    /// 解码线程是否已读到文件尾。
    eof: AtomicBool,
    /// 最近一次致命错误。
    error: Mutex<Option<String>>,
}

impl VideoShared {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            stop: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            seek_ms: AtomicU64::new(0),
            eof: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }

    /// 请求定位：先推进代次并清空队列，再唤醒解码线程执行解码器 flush + seek。
    fn request_seek(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.seek_ms
            .store((secs * 1000.0).round() as u64, Ordering::Release);
        lock(&self.queue).clear();
        self.ready.notify_all();
    }

    fn set_error(&self, error: String) {
        if let Ok(mut slot) = self.error.lock() {
            slot.get_or_insert(error);
        }
    }

    fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut slot| slot.take())
    }

    /// UI 取当前应显示的帧：丢弃旧代次与已过期帧，返回最新到期帧。
    ///
    /// `eager` 为真（暂停）时若队列里第一帧还在很短的将来（≤0.25s），也直接取走，
    /// 让暂停态下 seek / 首帧海报能显示画面；播放中则严格按 pts 到期取帧。
    fn frame_for(&self, now_secs: f64, eager: bool) -> Option<Vec<u8>> {
        let current_epoch = self.epoch.load(Ordering::Acquire);
        let mut chosen = None;
        let mut queue = lock(&self.queue);
        while let Some(front) = queue.front() {
            if front.epoch != current_epoch {
                queue.pop_front();
                continue;
            }
            let due = front.pts <= now_secs + 0.005;
            let eager_due = eager && front.pts <= now_secs + 0.25;
            if due || eager_due {
                chosen = queue.pop_front();
            } else {
                break;
            }
        }
        if chosen.is_some() {
            drop(queue);
            self.ready.notify_all();
        }
        chosen.map(|frame| frame.bgra)
    }
}

/// 视频解码线程句柄。
struct VideoWorker {
    shared: Arc<VideoShared>,
    handle: Option<JoinHandle<()>>,
}

impl VideoWorker {
    fn spawn(path: PathBuf) -> Self {
        let shared = Arc::new(VideoShared::new());
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("rgpui-video-ffmpeg".to_string())
            .spawn(move || {
                if let Err(error) = run_video_thread(&path, &worker_shared) {
                    worker_shared.set_error(error);
                }
            })
            .ok();
        Self { shared, handle }
    }

    fn frame_for(&self, now_secs: f64, eager: bool) -> Option<Vec<u8>> {
        self.shared.frame_for(now_secs, eager)
    }

    fn seek(&self, secs: f64) {
        self.shared.request_seek(secs);
    }

    fn take_error(&self) -> Option<String> {
        self.shared.take_error()
    }

    fn is_eof(&self) -> bool {
        self.shared.eof.load(Ordering::Acquire)
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.ready.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// 幂等初始化 FFmpeg；失败缓存错误，后续调用直接返回同一错误。
fn ensure_ffmpeg() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| ffmpeg::init().map_err(|error| format!("初始化 FFmpeg 失败: {error}")))
        .clone()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 打开输入并读取第一条视频轨与元数据；供 `open` 同步探测尺寸/时长/是否有音轨。
fn probe_input(path: &Path) -> Result<(u32, u32, Option<Duration>, bool), String> {
    ensure_ffmpeg()?;
    let input = ffmpeg::format::input(path).map_err(|error| format!("打开媒体失败: {error}"))?;
    let has_audio = input.streams().best(ffmpeg::media::Type::Audio).is_some();
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| "没有视频轨".to_string())?;
    let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .and_then(|context| context.decoder().video())
        .map_err(|error| format!("创建 FFmpeg 视频解码器失败: {error}"))?;
    let width = decoder.width();
    let height = decoder.height();
    if width == 0 || height == 0 {
        return Err("FFmpeg 视频轨尺寸无效".to_string());
    }
    let duration = duration_from_input(&input);
    Ok((width, height, duration, has_audio))
}

/// 容器总时长（微秒基），非正或非法时视为未知。
fn duration_from_input(input: &ffmpeg::format::context::Input) -> Option<Duration> {
    let micros = input.duration();
    if micros <= 0 {
        return None;
    }
    Duration::try_from_secs_f64(micros as f64 / AV_TIME_BASE).ok()
}

/// 视频解码线程入口：打开输入、解出 BGRA 帧并按背压推进。
fn run_video_thread(path: &Path, shared: &Arc<VideoShared>) -> Result<(), String> {
    ensure_ffmpeg()?;
    let mut input =
        ffmpeg::format::input(path).map_err(|error| format!("打开视频失败: {error}"))?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| "没有视频轨".to_string())?;
    let stream_index = stream.index();
    let time_base = stream.time_base();
    let time_base_secs = if time_base.denominator() != 0 {
        f64::from(time_base.numerator()) / f64::from(time_base.denominator())
    } else {
        0.0
    };
    let frame_rate = stream.rate();
    let fallback_step = if frame_rate.numerator() > 0 && frame_rate.denominator() > 0 {
        f64::from(frame_rate.denominator()) / f64::from(frame_rate.numerator())
    } else {
        1.0 / 30.0
    };
    let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(|error| format!("创建 FFmpeg 视频解码上下文失败: {error}"))?;
    let mut decoder = context
        .decoder()
        .video()
        .map_err(|error| format!("打开 FFmpeg 视频解码器失败: {error}"))?;
    let width = decoder.width();
    let height = decoder.height();
    let mut scaler = scaling::Context::get(
        decoder.format(),
        width,
        height,
        ffmpeg::format::Pixel::BGRA,
        width,
        height,
        scaling::Flags::BILINEAR,
    )
    .map_err(|error| format!("创建 FFmpeg 缩放器失败: {error}"))?;

    let mut local_epoch = shared.epoch.load(Ordering::Acquire);
    let mut last_pts = 0.0f64;
    let mut discard_before = f64::NEG_INFINITY;
    let mut eof = false;

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        // 1. 处理 seek 请求：flush 解码器并把解复用位置移到目标附近。
        let epoch = shared.epoch.load(Ordering::Acquire);
        if epoch != local_epoch {
            local_epoch = epoch;
            let target = shared.seek_ms.load(Ordering::Acquire) as f64 / 1000.0;
            let ts = (target * AV_TIME_BASE).round() as i64;
            if let Err(error) = input.seek(ts, ..ts) {
                shared.set_error(format!("FFmpeg 定位失败: {error}"));
            }
            decoder.flush();
            eof = false;
            shared.eof.store(false, Ordering::Release);
            last_pts = target;
            discard_before = target - 0.02;
            lock(&shared.queue).clear();
            continue;
        }
        // 2. 文件尾：等 seek 或停止。
        if eof {
            let guard = lock(&shared.queue);
            let _ = shared.ready.wait_timeout(guard, VIDEO_WAIT);
            continue;
        }
        // 3. 队列满时等消费方腾位置（或控制变化），避免无界堆帧。
        {
            let queue = lock(&shared.queue);
            if queue.len() >= FRAME_QUEUE_CAP {
                let _ = shared.ready.wait_timeout(queue, VIDEO_WAIT);
                continue;
            }
        }
        // 4. 读一个包并送入解码器。
        let next = {
            let mut packets = input.packets();
            packets
                .next()
                .map(|(stream, packet)| (stream.index(), packet))
        };
        match next {
            Some((index, packet)) => {
                if index == stream_index {
                    if let Err(error) = decoder.send_packet(&packet) {
                        // EAGAIN 等可恢复错误不致命；其余记录但继续尝试后续包。
                        shared.set_error(format!("FFmpeg 送包失败: {error}"));
                    }
                    drain_video_frames(
                        &mut decoder,
                        &mut scaler,
                        shared,
                        local_epoch,
                        time_base_secs,
                        fallback_step,
                        width,
                        height,
                        &mut last_pts,
                        &mut discard_before,
                    )?;
                }
            }
            None => {
                let _ = decoder.send_eof();
                drain_video_frames(
                    &mut decoder,
                    &mut scaler,
                    shared,
                    local_epoch,
                    time_base_secs,
                    fallback_step,
                    width,
                    height,
                    &mut last_pts,
                    &mut discard_before,
                )?;
                eof = true;
                shared.eof.store(true, Ordering::Release);
            }
        }
    }
    Ok(())
}

/// 取出解码器内部已就绪的所有帧，转 BGRA 后放入队列。
#[allow(clippy::too_many_arguments)]
fn drain_video_frames(
    decoder: &mut ffmpeg::decoder::Video,
    scaler: &mut scaling::Context,
    shared: &Arc<VideoShared>,
    local_epoch: u64,
    time_base_secs: f64,
    fallback_step: f64,
    width: u32,
    height: u32,
    last_pts: &mut f64,
    discard_before: &mut f64,
) -> Result<(), String> {
    let mut decoded = ffmpeg::frame::Video::empty();
    while decoder.receive_frame(&mut decoded).is_ok() {
        if shared.stop.load(Ordering::Acquire)
            || shared.epoch.load(Ordering::Acquire) != local_epoch
        {
            return Ok(());
        }
        let pts = decoded
            .timestamp()
            .map(|ts| ts as f64 * time_base_secs)
            .unwrap_or(*last_pts + fallback_step);
        *last_pts = pts;
        // seek 后的前导帧在目标之前：只解码不展示，省掉无意义的转换。
        if pts < *discard_before {
            continue;
        }
        *discard_before = f64::NEG_INFINITY;
        let mut converted = ffmpeg::frame::Video::empty();
        scaler
            .run(&decoded, &mut converted)
            .map_err(|error| format!("FFmpeg 转色失败: {error}"))?;
        let row_bytes = width as usize * 4;
        let stride = converted.stride(0);
        let source = converted.data(0);
        if stride < row_bytes || source.len() < stride * height as usize {
            return Err("FFmpeg 转色输出尺寸异常".to_string());
        }
        let mut bgra = vec![0u8; row_bytes * height as usize];
        for y in 0..height as usize {
            let src = &source[y * stride..y * stride + row_bytes];
            let dst = &mut bgra[y * row_bytes..(y + 1) * row_bytes];
            dst.copy_from_slice(src);
        }
        let mut queue = lock(&shared.queue);
        while queue.len() >= FRAME_QUEUE_CAP {
            queue.pop_front();
        }
        queue.push_back(VideoFrame {
            pts,
            bgra,
            epoch: local_epoch,
        });
    }
    Ok(())
}

/// 音频时钟锚点：`position` 是锚定时的源时间轴位置，`samples` 是当时的已播计数。
struct AudioClockAnchor {
    position: f64,
    samples: u64,
}

/// 音频线程与 cpal 回调共享状态。
struct AudioShared {
    ring: Mutex<VecDeque<f32>>,
    playing: AtomicBool,
    stop: AtomicBool,
    /// seek 代次与目标（f64 bits）。
    epoch: AtomicU64,
    seek_to: AtomicU64,
    volume: AtomicU32,
    muted: AtomicBool,
    error: Mutex<Option<String>>,
    /// 已交给声卡的样本数（含声道）。
    played_samples: AtomicU64,
    clock: Mutex<AudioClockAnchor>,
    /// 音轨播完或音频不可用后置位，画面回落墙钟。
    audio_ended: AtomicBool,
    output_rate: AtomicU64,
    out_channels: AtomicUsize,
}

impl AudioShared {
    fn new(volume: f32, muted: bool) -> Self {
        Self {
            ring: Mutex::new(VecDeque::new()),
            playing: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            seek_to: AtomicU64::new(0),
            volume: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
            muted: AtomicBool::new(muted),
            error: Mutex::new(None),
            played_samples: AtomicU64::new(0),
            clock: Mutex::new(AudioClockAnchor {
                position: 0.0,
                samples: 0,
            }),
            audio_ended: AtomicBool::new(false),
            output_rate: AtomicU64::new(0),
            out_channels: AtomicUsize::new(0),
        }
    }

    fn set_error(&self, error: String) {
        if let Ok(mut slot) = self.error.lock() {
            slot.get_or_insert(error);
        }
        // 音频不可用时停供时，让画面回落墙钟。
        self.audio_ended.store(true, Ordering::Release);
    }

    fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut slot| slot.take())
    }

    /// 音频主时钟在源时间轴上的位置；不可用/播完时返回 `None`。
    fn playback_position(&self) -> Option<Duration> {
        if self.audio_ended.load(Ordering::Acquire) {
            return None;
        }
        let rate = f64::from_bits(self.output_rate.load(Ordering::Relaxed));
        let channels = self.out_channels.load(Ordering::Relaxed) as u64;
        if rate <= 0.0 || channels == 0 {
            return None;
        }
        let anchor = lock(&self.clock);
        let played = self
            .played_samples
            .load(Ordering::Relaxed)
            .saturating_sub(anchor.samples);
        let secs = (anchor.position + (played as f64 / channels as f64) / rate).max(0.0);
        Duration::try_from_secs_f64(secs).ok()
    }

    /// 定位：清空缓冲并重置锚点；解码线程看到代次变化后 seek 解码器。
    fn request_seek(&self, secs: f64) {
        let target = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.seek_to.store(target.to_bits(), Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        lock(&self.ring).clear();
        *lock(&self.clock) = AudioClockAnchor {
            position: target,
            samples: self.played_samples.load(Ordering::Relaxed),
        };
        self.audio_ended.store(false, Ordering::Release);
    }

    fn has_ended(&self) -> bool {
        self.audio_ended.load(Ordering::Acquire)
    }
}

/// 音频解码/输出线程句柄。
struct AudioWorker {
    shared: Arc<AudioShared>,
    handle: Option<JoinHandle<()>>,
}

impl AudioWorker {
    /// 没有音轨时直接创建已结束的占位，避免启动无用解码线程。
    fn disabled() -> Self {
        let shared = Arc::new(AudioShared::new(1.0, false));
        shared.audio_ended.store(true, Ordering::Release);
        Self {
            shared,
            handle: None,
        }
    }

    fn spawn(path: PathBuf, volume: f32, muted: bool) -> Self {
        let shared = Arc::new(AudioShared::new(volume, muted));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("rgpui-video-ffmpeg-audio".to_string())
            .spawn(move || {
                if let Err(error) = run_audio_thread(&path, &worker_shared) {
                    worker_shared.set_error(error);
                }
            })
            .ok();
        Self { shared, handle }
    }

    fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Release);
    }

    fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Release);
    }

    fn seek(&self, secs: f64) {
        self.shared.request_seek(secs);
    }

    fn playback_position(&self) -> Option<Duration> {
        self.shared.playback_position()
    }

    fn has_ended(&self) -> bool {
        self.shared.has_ended()
    }

    fn take_error(&self) -> Option<String> {
        self.shared.take_error()
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// 音频线程入口：打开音频轨与默认输出设备，循环解包、重采样、填环形缓冲。
fn run_audio_thread(path: &Path, shared: &Arc<AudioShared>) -> Result<(), String> {
    ensure_ffmpeg()?;
    let mut input =
        ffmpeg::format::input(path).map_err(|error| format!("打开音频输入失败: {error}"))?;
    let Some(stream) = input.streams().best(ffmpeg::media::Type::Audio) else {
        // 没有音频轨：静音播放，画面回落墙钟。
        shared.audio_ended.store(true, Ordering::Release);
        return Ok(());
    };
    let stream_index = stream.index();
    let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(|error| format!("创建 FFmpeg 音频解码上下文失败: {error}"))?;
    let mut decoder = context
        .decoder()
        .audio()
        .map_err(|error| format!("打开 FFmpeg 音频解码器失败: {error}"))?;
    decoder
        .set_parameters(stream.parameters())
        .map_err(|error| format!("应用 FFmpeg 音频参数失败: {error}"))?;
    let src_format = decoder.format();
    let src_rate = decoder.rate();
    let src_layout = {
        let layout = decoder.channel_layout();
        if layout.bits() == 0 {
            ffmpeg::ChannelLayout::default(i32::from(decoder.channels()))
        } else {
            layout
        }
    };
    if src_rate == 0 {
        return Err("FFmpeg 音频轨采样率无效".to_string());
    }

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "没有可用的音频输出设备".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("读取音频输出配置失败: {error}"))?;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let out_rate = f64::from(config.sample_rate);
    let out_channels = usize::from(config.channels);
    if out_rate <= 0.0 || out_channels == 0 {
        return Err("音频输出配置非法".to_string());
    }
    shared
        .output_rate
        .store(out_rate.to_bits(), Ordering::Relaxed);
    shared.out_channels.store(out_channels, Ordering::Relaxed);

    let stream = build_output_stream(sample_format, &device, &config, Arc::clone(shared))?;
    stream
        .play()
        .map_err(|error| format!("启动音频输出失败: {error}"))?;

    let out_layout = ffmpeg::ChannelLayout::default(out_channels as i32);
    let out_format = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);
    let out_sample_rate = out_rate.round().max(1.0) as u32;
    let mut resampler = resampling::Context::get(
        src_format,
        src_layout,
        src_rate,
        out_format,
        out_layout,
        out_sample_rate,
    )
    .map_err(|error| format!("创建 FFmpeg 重采样器失败: {error}"))?;
    let ring_cap = ((out_rate * out_channels as f64 * AUDIO_BUFFER_SECS) as usize)
        .max(out_channels.saturating_mul(1024));

    let mut local_epoch = shared.epoch.load(Ordering::Acquire);
    let mut eof = false;

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        // seek：重建重采样器以丢弃内部旧样本，再 flush 解码器。
        let epoch = shared.epoch.load(Ordering::Acquire);
        if epoch != local_epoch {
            local_epoch = epoch;
            let target = f64::from_bits(shared.seek_to.load(Ordering::Relaxed)).max(0.0);
            let ts = (target * AV_TIME_BASE).round() as i64;
            if let Err(error) = input.seek(ts, ..ts) {
                shared.set_error(format!("FFmpeg 音频定位失败: {error}"));
            }
            decoder.flush();
            resampler = resampling::Context::get(
                src_format,
                src_layout,
                src_rate,
                out_format,
                out_layout,
                out_sample_rate,
            )
            .map_err(|error| format!("重建 FFmpeg 重采样器失败: {error}"))?;
            lock(&shared.ring).clear();
            eof = false;
            shared.audio_ended.store(false, Ordering::Release);
        }
        if !shared.playing.load(Ordering::Acquire) {
            thread::sleep(AUDIO_POLL);
            continue;
        }
        if eof {
            // 播完且缓冲排空：停供时（画面回落墙钟），等 seek 或停止。
            if lock(&shared.ring).is_empty() {
                shared.audio_ended.store(true, Ordering::Release);
            }
            thread::sleep(AUDIO_POLL);
            continue;
        }
        if lock(&shared.ring).len() >= ring_cap {
            thread::sleep(AUDIO_POLL);
            continue;
        }
        let next = {
            let mut packets = input.packets();
            packets
                .next()
                .map(|(stream, packet)| (stream.index(), packet))
        };
        match next {
            Some((index, packet)) => {
                if index == stream_index {
                    if let Err(error) = decoder.send_packet(&packet) {
                        shared.set_error(format!("FFmpeg 音频送包失败: {error}"));
                    }
                    drain_audio_frames(
                        &mut decoder,
                        &mut resampler,
                        shared,
                        local_epoch,
                        ring_cap,
                    )?;
                }
            }
            None => {
                let _ = decoder.send_eof();
                drain_audio_frames(&mut decoder, &mut resampler, shared, local_epoch, ring_cap)?;
                // 把重采样器内部延迟样本也吐出来。
                flush_resampler(&mut resampler, shared, local_epoch, ring_cap);
                eof = true;
            }
        }
    }
    drop(stream);
    Ok(())
}

/// 取出解码器内部已就绪的音频帧，重采样为 f32 交错样本后填入环形缓冲。
fn drain_audio_frames(
    decoder: &mut ffmpeg::decoder::Audio,
    resampler: &mut resampling::Context,
    shared: &Arc<AudioShared>,
    local_epoch: u64,
    ring_cap: usize,
) -> Result<(), String> {
    let mut decoded = ffmpeg::frame::Audio::empty();
    while decoder.receive_frame(&mut decoded).is_ok() {
        if shared.stop.load(Ordering::Acquire)
            || shared.epoch.load(Ordering::Acquire) != local_epoch
        {
            return Ok(());
        }
        let mut resampled = ffmpeg::frame::Audio::empty();
        resampler
            .run(&decoded, &mut resampled)
            .map_err(|error| format!("FFmpeg 重采样失败: {error}"))?;
        push_pcm(&resampled, shared, local_epoch, ring_cap);
    }
    Ok(())
}

/// 吐尽重采样器延迟样本，避免音轨尾部被截掉。
fn flush_resampler(
    resampler: &mut resampling::Context,
    shared: &Arc<AudioShared>,
    local_epoch: u64,
    ring_cap: usize,
) {
    for _ in 0..16 {
        if shared.stop.load(Ordering::Acquire)
            || shared.epoch.load(Ordering::Acquire) != local_epoch
        {
            return;
        }
        let mut resampled = ffmpeg::frame::Audio::empty();
        match resampler.flush(&mut resampled) {
            Ok(delay) => {
                push_pcm(&resampled, shared, local_epoch, ring_cap);
                if delay.is_none() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// 把一帧打包 f32 音频写入环形缓冲（超出目标容量时截断，靠背压恢复）。
fn push_pcm(
    frame: &ffmpeg::frame::Audio,
    shared: &Arc<AudioShared>,
    local_epoch: u64,
    ring_cap: usize,
) {
    if shared.epoch.load(Ordering::Acquire) != local_epoch {
        return;
    }
    let data = frame.data(0);
    let mut ring = lock(&shared.ring);
    let mut index = 0usize;
    while index + 4 <= data.len() && ring.len() < ring_cap {
        let sample = f32::from_ne_bytes([
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]);
        ring.push_back(sample);
        index += 4;
    }
}

/// 按设备采样格式分发到泛型流构建。
fn build_output_stream(
    format: cpal::SampleFormat,
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<AudioShared>,
) -> Result<cpal::Stream, String> {
    let built = match format {
        cpal::SampleFormat::F32 => build_stream::<f32>(device, config, shared),
        cpal::SampleFormat::F64 => build_stream::<f64>(device, config, shared),
        cpal::SampleFormat::I8 => build_stream::<i8>(device, config, shared),
        cpal::SampleFormat::U8 => build_stream::<u8>(device, config, shared),
        cpal::SampleFormat::I16 => build_stream::<i16>(device, config, shared),
        cpal::SampleFormat::U16 => build_stream::<u16>(device, config, shared),
        cpal::SampleFormat::I24 => build_stream::<cpal::I24>(device, config, shared),
        cpal::SampleFormat::U24 => build_stream::<cpal::U24>(device, config, shared),
        cpal::SampleFormat::I32 => build_stream::<i32>(device, config, shared),
        cpal::SampleFormat::U32 => build_stream::<u32>(device, config, shared),
        cpal::SampleFormat::I64 => build_stream::<i64>(device, config, shared),
        cpal::SampleFormat::U64 => build_stream::<u64>(device, config, shared),
        other => return Err(format!("不支持的音频输出采样格式: {other:?}")),
    };
    built.map_err(|error| format!("创建音频输出流失败: {error}"))
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<AudioShared>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let error_shared = Arc::clone(&shared);
    device.build_output_stream::<T, _, _>(
        *config,
        move |data, _info| fill_output::<T>(data, &shared),
        move |error| error_shared.set_error(format!("音频输出流错误: {error}")),
        None,
    )
}

/// cpal 回调：从环形缓冲取样本，按播放/静音/音量缩放后写入设备缓冲。
fn fill_output<T>(data: &mut [T], shared: &AudioShared)
where
    T: SizedSample + FromSample<f32>,
{
    if !shared.playing.load(Ordering::Acquire) {
        for out in data.iter_mut() {
            *out = T::from_sample(0.0f32);
        }
        return;
    }
    let muted = shared.muted.load(Ordering::Acquire);
    let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
    let gain = if muted { 0.0 } else { volume_gain(volume) };
    let mut ring = lock(&shared.ring);
    let mut popped = 0u64;
    for out in data.iter_mut() {
        let sample = match ring.pop_front() {
            Some(sample) => {
                popped += 1;
                sample
            }
            None => 0.0,
        };
        *out = T::from_sample(sample * gain);
    }
    if popped > 0 {
        shared.played_samples.fetch_add(popped, Ordering::Relaxed);
    }
}

/// FFmpeg 解码播放器：实现 `Player` 接缝供 `video().player(entity)` 使用。
pub struct FfmpegPlayer {
    width: u32,
    height: u32,
    clock: Clock,
    video: VideoWorker,
    audio: AudioWorker,
    uploader: Uploader,
    last_surface: Option<SurfaceSource>,
    pending_release: Option<Box<dyn FnOnce() + 'static>>,
    last_error: Option<String>,
    audio_error: Option<String>,
    volume: f32,
    muted: bool,
    heartbeat_started: bool,
}

impl FfmpegPlayer {
    /// 打开媒体文件并启动后台解码线程（默认暂停，由调用方 `play()`）。
    ///
    /// 只接受带视频轨的文件；纯音频文件请用音频后端。音频不可用（无音轨/无声卡）
    /// 只记录到 [`Self::audio_error`]，视频继续静音播放。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let (width, height, duration, has_audio) = probe_input(path)?;
        let video = VideoWorker::spawn(path.to_path_buf());
        let audio = if has_audio {
            AudioWorker::spawn(path.to_path_buf(), 1.0, false)
        } else {
            AudioWorker::disabled()
        };
        let uploader = Uploader::new(width, height)?;
        Ok(Self {
            width,
            height,
            clock: Clock::new(duration, true),
            video,
            audio,
            uploader,
            last_surface: None,
            pending_release: None,
            last_error: None,
            audio_error: None,
            volume: 1.0,
            muted: false,
            heartbeat_started: false,
        })
    }

    /// 视频尺寸（物理像素）。
    pub fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.width as i32),
            height: DevicePixels(self.height as i32),
        }
    }

    /// 最近一次视频/上传错误。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 音频侧错误（无音轨、无声卡、格式不支持等）。
    pub fn audio_error(&self) -> Option<String> {
        self.audio_error.clone()
    }

    /// 音频主时钟位置；无音轨/无声卡/播完时为 `None`。
    pub fn audio_playback_position(&self) -> Option<Duration> {
        self.audio.playback_position()
    }

    /// 画面位置减音频位置（秒），口径与 `RuzoraPlayer` 一致。
    pub fn av_sync_delta_secs(&self) -> Option<f64> {
        let video = self.clock.position_at(Instant::now()).as_secs_f64();
        sync_delta_secs(
            video,
            self.audio
                .playback_position()
                .map(|position| position.as_secs_f64()),
        )
    }

    /// 启动控制条心跳：推进/校正时钟并在需要时驱动界面重绘。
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
                    if player
                        .clock
                        .duration()
                        .is_some_and(|duration| player.clock.position_at(now) >= duration)
                    {
                        player.clock.pause(now);
                        player.audio.set_playing(false);
                    }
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

    /// 开始或恢复播放；播到结尾后再播会拉回起点重新解码与供时。
    fn resume(&mut self, now: Instant) {
        let at_end = self
            .clock
            .duration()
            .is_some_and(|duration| self.clock.position_at(now) >= duration);
        if self.video.is_eof() || at_end {
            self.video.seek(0.0);
            self.audio.seek(0.0);
        } else if self.audio.has_ended() {
            // 音轨已播完但画面还在继续：按当前位置重新供时。
            self.audio.seek(self.clock.position_at(now).as_secs_f64());
        }
        self.clock.play(now);
        self.audio.set_playing(true);
    }

    /// 取当前应显示的帧并上传为同设备纹理帧。沿用上一帧时返回 `None`。
    fn frame_for_now(
        &mut self,
        now: Duration,
    ) -> Option<(SurfaceSource, Box<dyn FnOnce() + 'static>)> {
        if let Some(error) = self.video.take_error() {
            self.last_error = Some(error);
        }
        if let Some(error) = self.audio.take_error() {
            self.audio_error = Some(error);
        }
        let eager = !self.clock.is_playing();
        let bgra = self.video.frame_for(now.as_secs_f64(), eager)?;
        match self.uploader.upload(&bgra) {
            Ok(framed) => framed,
            Err(error) => {
                self.last_error = Some(error);
                None
            }
        }
    }

    /// 把新帧存入缓存；`release` 暂存供本次 paint 取走。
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

impl Player for FfmpegPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        // 无设备时上传会失败并落进 last_error；这里仍沿用缓存避免画空。
        let fresh = self.frame_for_now(self.clock.position_at(Instant::now()));
        self.present_framed(fresh)
    }

    fn surface_with_device(&mut self, device: &mut dyn Any) -> Option<SurfaceSource> {
        let Some(handle) = device.downcast_mut::<WindowsRenderDevice>() else {
            return self.last_surface.clone();
        };
        if let Err(error) = self
            .uploader
            .ensure_slots(&handle.device, &handle.device_context)
        {
            self.last_error = Some(error);
            return self.last_surface.clone();
        }
        let fresh = self.frame_for_now(self.clock.position_at(Instant::now()));
        self.present_framed(fresh)
    }

    fn take_release(&mut self) -> Option<Box<dyn FnOnce() + 'static>> {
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
    }

    fn toggle(&mut self) {
        let now = Instant::now();
        self.clock.cancel_scrub();
        if self.clock.is_playing() {
            self.clock.pause(now);
            self.audio.set_playing(false);
        } else {
            self.resume(now);
        }
    }

    fn position(&self) -> Duration {
        self.clock.position_at(Instant::now())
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
        let target = self.clock.position_at(now).as_secs_f64();
        self.video.seek(target);
        self.audio.seek(target);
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

    fn scrub_started(&mut self) {
        self.clock.scrub_started(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
    }

    fn scrub_ended(&mut self) {
        self.clock.scrub_ended(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
    }

    fn scrubbing(&self) -> bool {
        self.clock.scrubbing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 示例素材路径：与 ruzora 兄弟仓库共享 assets。
    fn ruzora_asset(relative: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets")
            .join(relative)
    }

    /// 探测 sample.mp4：应有非零尺寸、可读时长，并识别出存在音轨。
    #[test]
    fn probes_sample_video_metadata() {
        let path = ruzora_asset("sample.mp4");
        if !path.exists() {
            return;
        }
        let probed = probe_input(&path);
        assert!(probed.is_ok(), "探测 sample.mp4 失败: {probed:?}");
        if let Ok((width, height, duration, has_audio)) = probed {
            assert!(width > 0 && height > 0);
            assert!(duration.is_some_and(|duration| duration.as_secs_f64() > 0.5));
            assert!(has_audio);
        }
    }

    /// 同步解码一段视频的首帧并转 BGRA，供测试验证解码与转色链路。
    fn decode_first_frame_bgra(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
        ensure_ffmpeg()?;
        let mut input =
            ffmpeg::format::input(path).map_err(|error| format!("打开失败: {error}"))?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or_else(|| "没有视频轨".to_string())?;
        let stream_index = stream.index();
        let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|error| format!("创建解码上下文失败: {error}"))?;
        let mut decoder = context
            .decoder()
            .video()
            .map_err(|error| format!("打开视频解码器失败: {error}"))?;
        let width = decoder.width();
        let height = decoder.height();
        let mut scaler = scaling::Context::get(
            decoder.format(),
            width,
            height,
            ffmpeg::format::Pixel::BGRA,
            width,
            height,
            scaling::Flags::BILINEAR,
        )
        .map_err(|error| format!("创建缩放器失败: {error}"))?;
        let packets = input.packets();
        for (stream, packet) in packets {
            if stream.index() != stream_index {
                continue;
            }
            if decoder.send_packet(&packet).is_err() {
                continue;
            }
            let mut decoded = ffmpeg::frame::Video::empty();
            if decoder.receive_frame(&mut decoded).is_ok() {
                let mut converted = ffmpeg::frame::Video::empty();
                scaler
                    .run(&decoded, &mut converted)
                    .map_err(|error| format!("转色失败: {error}"))?;
                let row_bytes = width as usize * 4;
                let stride = converted.stride(0);
                let source = converted.data(0);
                let mut bgra = vec![0u8; row_bytes * height as usize];
                for y in 0..height as usize {
                    bgra[y * row_bytes..(y + 1) * row_bytes]
                        .copy_from_slice(&source[y * stride..y * stride + row_bytes]);
                }
                return Ok((width, height, bgra));
            }
        }
        Err("未解出视频帧".to_string())
    }

    /// 同步解码 sample.mp4 的首帧并转 BGRA：像素数据非全零且长度正确。
    #[test]
    fn decodes_first_frame_to_non_empty_bgra() {
        let path = ruzora_asset("sample.mp4");
        if !path.exists() {
            return;
        }
        let decoded = decode_first_frame_bgra(&path);
        assert!(decoded.is_ok(), "首帧解码失败: {decoded:?}");
        if let Ok((width, height, bgra)) = decoded {
            assert_eq!(bgra.len(), width as usize * height as usize * 4);
            assert!(bgra.iter().any(|&byte| byte != 0), "首帧像素不应全零");
        }
    }

    /// 同步解码首段音频并重采样为 f32：应得到非空且非全零的 PCM 样本。
    #[test]
    fn decodes_first_audio_chunk_to_non_zero_pcm() {
        let path = ruzora_asset("sample.mp4");
        if !path.exists() {
            return;
        }
        let decoded = decode_first_audio_chunk(&path);
        assert!(decoded.is_ok(), "音频解码失败: {decoded:?}");
        if let Ok(samples) = decoded {
            assert!(!samples.is_empty(), "应解出音频样本");
            assert!(
                samples.iter().any(|&sample| sample.abs() > 1e-4),
                "音频样本不应全零"
            );
        }
    }

    /// 同步解码一段音频的首帧并重采样成 48k 立体声 f32 交错样本。
    fn decode_first_audio_chunk(path: &Path) -> Result<Vec<f32>, String> {
        ensure_ffmpeg()?;
        let mut input =
            ffmpeg::format::input(path).map_err(|error| format!("打开失败: {error}"))?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Audio)
            .ok_or_else(|| "没有音频轨".to_string())?;
        let stream_index = stream.index();
        let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|error| format!("创建音频解码上下文失败: {error}"))?;
        let mut decoder = context
            .decoder()
            .audio()
            .map_err(|error| format!("打开音频解码器失败: {error}"))?;
        let src_format = decoder.format();
        let src_rate = decoder.rate();
        let layout = decoder.channel_layout();
        let src_layout = if layout.bits() == 0 {
            ffmpeg::ChannelLayout::default(i32::from(decoder.channels()))
        } else {
            layout
        };
        let mut resampler = resampling::Context::get(
            src_format,
            src_layout,
            src_rate,
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
            ffmpeg::ChannelLayout::STEREO,
            48_000,
        )
        .map_err(|error| format!("创建重采样器失败: {error}"))?;
        let packets = input.packets();
        // 首包可能是 AAC priming 静音，多取几帧再判断非零。
        let mut collected = Vec::new();
        let mut frames = 0usize;
        for (stream, packet) in packets {
            if stream.index() != stream_index {
                continue;
            }
            if decoder.send_packet(&packet).is_err() {
                continue;
            }
            let mut decoded = ffmpeg::frame::Audio::empty();
            while decoder.receive_frame(&mut decoded).is_ok() {
                let mut resampled = ffmpeg::frame::Audio::empty();
                resampler
                    .run(&decoded, &mut resampled)
                    .map_err(|error| format!("重采样失败: {error}"))?;
                let data = resampled.data(0);
                collected.extend(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|chunk| f32::from_ne_bytes(*chunk)),
                );
                frames += 1;
                if frames >= 8 {
                    return Ok(collected);
                }
            }
        }
        if collected.is_empty() {
            Err("未解出音频帧".to_string())
        } else {
            Ok(collected)
        }
    }

    /// 队列只保留最新到期帧；旧代次帧在 seek 后被丢弃。
    #[test]
    fn video_queue_selects_latest_due_frame_and_drops_stale_epoch() {
        let shared = VideoShared::new();
        {
            let mut queue = lock(&shared.queue);
            queue.push_back(VideoFrame {
                pts: 0.0,
                bgra: vec![1],
                epoch: 0,
            });
            queue.push_back(VideoFrame {
                pts: 0.05,
                bgra: vec![2],
                epoch: 0,
            });
            queue.push_back(VideoFrame {
                pts: 0.5,
                bgra: vec![3],
                epoch: 0,
            });
        }
        // now=0.1 时应取到 pts=0.05 的最新到期帧，且不影响未到期的 0.5 帧。
        assert_eq!(shared.frame_for(0.1, false), Some(vec![2]));
        assert_eq!(shared.frame_for(0.1, false), None);
        // 暂停（eager）时 0.5s 的帧离当前够近也可展示。
        assert_eq!(shared.frame_for(0.4, true), Some(vec![3]));
        // seek 后旧代次帧作废。
        shared.request_seek(5.0);
        {
            let mut queue = lock(&shared.queue);
            queue.push_back(VideoFrame {
                pts: 5.0,
                bgra: vec![9],
                epoch: 0,
            });
            queue.push_back(VideoFrame {
                pts: 5.0,
                bgra: vec![8],
                epoch: shared.epoch.load(Ordering::Acquire),
            });
        }
        assert_eq!(shared.frame_for(5.0, false), Some(vec![8]));
    }

    /// 音频时钟位置按已播样本推进；播完标记后返回 `None` 回落墙钟。
    #[test]
    fn audio_position_tracks_played_samples_and_ends() {
        let shared = AudioShared::new(1.0, false);
        shared
            .output_rate
            .store(48_000.0f64.to_bits(), Ordering::Relaxed);
        shared.out_channels.store(2, Ordering::Relaxed);
        shared.played_samples.store(48_000, Ordering::Relaxed);
        let position = shared.playback_position();
        assert!(position.is_some());
        if let Some(position) = position {
            assert!((position.as_secs_f64() - 0.5).abs() < 1e-6);
        }
        shared.request_seek(10.0);
        let position = shared.playback_position();
        assert!(position.is_some());
        if let Some(position) = position {
            assert!((position.as_secs_f64() - 10.0).abs() < 1e-6);
        }
        shared.audio_ended.store(true, Ordering::Release);
        assert!(shared.playback_position().is_none());
    }
}
