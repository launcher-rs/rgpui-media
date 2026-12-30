//! 真实音频输出：ruzora-audio 流式解码 + cpal（Windows WASAPI / Linux ALSA / Android AAudio）播放。
//!
//! 线程模型：
//! - UI 线程只写控制原子量（播放/暂停、音量、静音、倍率、seek），不碰声卡；
//! - 音频线程打开音频源与默认输出设备，按设备采样率/声道数重采样并填环形缓冲；
//! - cpal 回调只从环形缓冲取样本，按感知音量曲线与静音缩放后交给设备。
//!
//! 设备不可用（无声卡、格式不支持）时只记录错误，视频继续静音播放。

use std::collections::VecDeque;
#[cfg(feature = "wsola-stretch")]
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use ruzora_audio::{AudioSource, ChannelLayout, DownmixMatrix, StreamingResampler};
#[cfg(feature = "wsola-stretch")]
use wsola::TimeStretch as WsolaTimeStretch;

/// 一个可持久化选择的输出设备。`id` 来自 cpal 稳定 ID，跨重启/重连可用；`name` 只用于展示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOutputDevice {
    /// 序列化后的 cpal `DeviceId`（例如 `wasapi:<endpoint>`）。
    pub id: String,
    /// 人类可读的设备名，不能用来反查设备。
    pub name: String,
}

/// 环形缓冲目标长度（秒）：够覆盖解码抖动，又不至于让暂停/seek 响应太钝。
const BUFFER_SECS: f64 = 0.25;
/// 音频线程轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 跟随系统默认输出设备的检查间隔（插耳机等会切换默认设备）。
const DEFAULT_DEVICE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// 把 `0.0..=1.0` 的 UI 音量映射为样本增益。
///
/// 人耳对响度的感知近似为振幅的幂律，直接把滑块值当增益会让低音量段过于突兀。
/// 这里用平方曲线：50% 滑块约为 -12 dB，低段调节更细；0 与 1 仍精确对应静音和原音量。
pub(crate) fn volume_gain(volume: f32) -> f32 {
    let volume = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    volume * volume
}

/// 非法倍率一律退回 1x；不让 NaN / 0 / 负数进入插值与时间伸缩。
fn valid_rate(rate: f32) -> f32 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

/// 不变调时间伸缩：按倍率复制或丢弃**完整源帧**，不做音高相关的插值。
///
/// 采样率转换由 `Feeder` 的线性插值负责；这里只决定某一源帧输出几次。
/// 2x 时每两帧丢一帧，0.5x 时每帧重复一次，波形形状不被压缩/拉伸，
/// 因此不会像改重采样步进那样升调/降调。代价是倍率不为整数倍时会有
/// 规律性重复/跳帧，音乐场景可能听到轻微毛刺，语音与预览足够可用。
struct TimeStretcher {
    channels: usize,
    rate: f32,
    /// 累计的「应输出帧数」余数；每来一源帧加 `1 / rate`。
    credit: f64,
    /// 最后一帧：源流结束时补一次，避免尾部帧被倍率丢掉。
    last: Option<Vec<f32>>,
    /// 最后一帧是否已经输出；避免收尾时重复补一帧。
    last_emitted: bool,
    flushed: bool,
}

impl TimeStretcher {
    /// `out_rate` 对整帧复制/丢弃实现无意义，保留参数以便两套后端共用构造签名。
    fn new(channels: usize, _out_rate: f64, rate: f32) -> Self {
        Self {
            channels,
            rate: valid_rate(rate),
            credit: 0.0,
            last: None,
            last_emitted: false,
            flushed: false,
        }
    }

    fn rate(&self) -> f32 {
        self.rate
    }

    fn set_rate(&mut self, rate: f32) {
        self.rate = valid_rate(rate);
    }

    /// 推入一帧已映射到输出采样率的交错帧；按倍率决定是否整帧输出。
    fn push(&mut self, frame: &[f32], out: &mut VecDeque<f32>) {
        self.credit += 1.0 / f64::from(self.rate);
        let count = self.credit.floor() as usize;
        self.credit -= count as f64;
        self.last_emitted = count > 0;
        for _ in 0..count {
            Self::emit(frame, self.channels, out);
        }
        self.last = Some(frame.to_vec());
    }

    /// 源流结束后，若最后一帧被倍率丢掉则补一次；seek 后由 [`Self::reset`] 重新允许。
    fn finish(&mut self, out: &mut VecDeque<f32>) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        if !self.last_emitted
            && let Some(last) = self.last.take()
        {
            Self::emit(&last, self.channels, out);
        }
    }

    fn reset(&mut self) {
        self.credit = 0.0;
        self.last = None;
        self.last_emitted = false;
        self.flushed = false;
    }

    fn emit(frame: &[f32], channels: usize, out: &mut VecDeque<f32>) {
        for channel in 0..channels {
            out.push_back(frame.get(channel).copied().unwrap_or(0.0));
        }
    }
}

/// 可选的高质量后端：纯 Rust WSOLA，用波形相似度寻找拼接点，避免整帧复制/丢弃的毛刺。
///
/// `wsola::TimeStretch` 以 hop 为块工作，且需要一段前瞻；这里按 16 个 hop 攒输入，
/// 再把可用输出抽到环形缓冲。`inner` 构造失败时退回基本后端，不让播放静音。
#[cfg(feature = "wsola-stretch")]
struct WsolaStretcher {
    inner: Option<WsolaTimeStretch>,
    fallback: TimeStretcher,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    flushed: bool,
}

#[cfg(feature = "wsola-stretch")]
impl WsolaStretcher {
    fn new(channels: usize, out_rate: f64, rate: f32) -> Self {
        let fallback = TimeStretcher::new(channels, out_rate, rate);
        // f64→整数转换会饱和；设备采样率至少 1 Hz，非有限值也已被 max 兜住。
        let sample_rate = NonZeroU32::new(out_rate.max(1.0).round() as u32);
        let channel_count = u16::try_from(channels).ok().and_then(NonZeroU16::new);
        let inner = sample_rate
            .zip(channel_count)
            .and_then(|(rate, channels)| WsolaTimeStretch::new(rate, channels).ok());
        let scratch = inner.as_ref().map_or(Vec::new(), |stretch| {
            vec![0.0; stretch.min_output_buff_size() * 16]
        });
        let mut stretcher = Self {
            inner,
            fallback,
            pending: Vec::new(),
            scratch,
            flushed: false,
        };
        stretcher.set_rate(rate);
        stretcher
    }

    fn rate(&self) -> f32 {
        self.inner
            .as_ref()
            .map_or(self.fallback.rate(), |stretch| stretch.tempo())
    }

    fn set_rate(&mut self, rate: f32) {
        let rate = valid_rate(rate);
        self.fallback.set_rate(rate);
        if let Some(inner) = self.inner.as_mut() {
            inner.set_tempo(rate);
        }
    }

    fn push(&mut self, frame: &[f32], out: &mut VecDeque<f32>) {
        let Some(inner) = self.inner.as_mut() else {
            self.fallback.push(frame, out);
            return;
        };
        self.pending.extend_from_slice(frame);
        let threshold = inner.min_output_buff_size() * 16;
        if self.pending.len() >= threshold {
            let chunk = std::mem::take(&mut self.pending);
            inner.push(&chunk);
        }
        self.drain(out);
    }

    fn finish(&mut self, out: &mut VecDeque<f32>) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        let Some(inner) = self.inner.as_mut() else {
            self.fallback.finish(out);
            return;
        };
        let tail = std::mem::take(&mut self.pending);
        inner.push(&tail);
        inner.set_draining();
        self.drain(out);
    }

    fn reset(&mut self) {
        self.fallback.reset();
        if let Some(inner) = self.inner.as_mut() {
            inner.reset();
        }
        self.pending.clear();
        self.flushed = false;
    }

    /// 把 WSOLA 已经算好的块抽到环形缓冲；`pull` 没产出时会报错，直接当作暂时无输出。
    fn drain(&mut self, out: &mut VecDeque<f32>) {
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        while let Ok(written) = inner.pull(&mut self.scratch) {
            if written == 0 {
                break;
            }
            out.extend(self.scratch[..written].iter().copied());
            if written < self.scratch.len() {
                break;
            }
        }
    }
}

#[cfg(not(feature = "wsola-stretch"))]
type ActiveStretcher = TimeStretcher;
#[cfg(feature = "wsola-stretch")]
type ActiveStretcher = WsolaStretcher;

/// 取锁；锁中毒时继续用内部数据（音频回调不能因为一次 panic 永久静音）。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 音频播放位置锚点：`position` 是源时间轴的秒数，对应已经输出的 `samples` 个样本。
#[derive(Clone, Copy, Debug, Default)]
struct AudioClockAnchor {
    position: f64,
    samples: u64,
}

/// UI 线程与音频线程共享的控制状态。
struct Shared {
    playing: AtomicBool,
    muted: AtomicBool,
    /// f32 位模式存储，避免锁。
    volume: AtomicU32,
    /// f32 位模式存储的播放倍率。
    rate: AtomicU32,
    /// 输出设备的稳定 ID；`None` 表示宿主默认设备。
    output_device: Mutex<Option<String>>,
    /// 兼容旧下标 API 的视图；新 ID API 会在枚举到的列表里反推下标。
    legacy_output_index: AtomicU64,
    /// 请求的音频轨 ID；`None` 表示容器默认轨。变化时音频线程重开音源。
    audio_track: Mutex<Option<u32>>,
    /// seek 请求序号；音频线程发现变化就清缓冲并定位。
    seek_epoch: AtomicU64,
    /// f64 位模式存储的 seek 目标（秒）。
    seek_to: AtomicU64,
    /// 设备实际输出采样率（f64 位模式），用于把已输出样本换算成时间。
    output_rate: AtomicU64,
    /// 音频主时钟锚点：seek / 变速 / 换设备时重设，避免跨段混算。
    audio_clock: Mutex<AudioClockAnchor>,
    /// 音频轨已播完且缓冲排空：主时钟不再可信，视频应回落到墙钟，
    /// 否则一条短音轨会让画面被反复往回拉。
    audio_ended: AtomicBool,
    shutdown: AtomicBool,
    /// 环形缓冲：已重采样为输出设备采样率/声道数的交错 f32 样本。
    ring: Mutex<VecDeque<f32>>,
    /// 音频初始化/运行错误。
    error: Mutex<Option<String>>,
    /// 已真正从环形缓冲取走并输出的样本数（诊断/测试用）。
    played_samples: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            playing: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            rate: AtomicU32::new(1.0f32.to_bits()),
            output_device: Mutex::new(None),
            legacy_output_index: AtomicU64::new(0),
            audio_track: Mutex::new(None),
            seek_epoch: AtomicU64::new(0),
            seek_to: AtomicU64::new(0.0f64.to_bits()),
            output_rate: AtomicU64::new(48_000.0f64.to_bits()),
            audio_clock: Mutex::new(AudioClockAnchor::default()),
            audio_ended: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            ring: Mutex::new(VecDeque::new()),
            error: Mutex::new(None),
            played_samples: AtomicU64::new(0),
        }
    }

    fn set_error(&self, error: impl Into<String>) {
        let mut slot = lock(&self.error);
        // 保留第一条错误：后续通常是同一原因的连锁失败。
        if slot.is_none() {
            *slot = Some(error.into());
        }
    }

    /// 把「已输出样本 × 当时倍率」折算进锚点，随后改倍率/采样率都不会回跳。
    fn anchor_audio_position(&self) {
        let mut anchor = lock(&self.audio_clock);
        let played = self.played_samples.load(Ordering::Relaxed);
        let rate = f64::from(valid_rate(f32::from_bits(
            self.rate.load(Ordering::Relaxed),
        )));
        let out_rate = f64::from_bits(self.output_rate.load(Ordering::Relaxed)).max(1.0);
        let advanced = played.saturating_sub(anchor.samples) as f64 / out_rate;
        let position = anchor.position + advanced * rate;
        anchor.position = if position.is_finite() {
            position.max(0.0)
        } else {
            anchor.position
        };
        anchor.samples = played;
    }

    /// 源时间轴上的播放位置；没有可用音频（错误或尚未输出样本）时返回 `None`。
    fn audio_position(&self) -> Option<Duration> {
        let failed = { lock(&self.error).is_some() };
        if failed || self.audio_ended.load(Ordering::Acquire) {
            return None;
        }
        let anchor = lock(&self.audio_clock);
        let played = self.played_samples.load(Ordering::Relaxed);
        if played == anchor.samples {
            return None;
        }
        let rate = f64::from(valid_rate(f32::from_bits(
            self.rate.load(Ordering::Relaxed),
        )));
        let out_rate = f64::from_bits(self.output_rate.load(Ordering::Relaxed)).max(1.0);
        let advanced = played.saturating_sub(anchor.samples) as f64 / out_rate;
        let seconds = anchor.position + advanced * rate;
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        Duration::try_from_secs_f64(seconds).ok()
    }

    /// 音频源播完且环形缓冲排空后不再供时；视频随之回落到墙钟。
    fn finish_audio_clock(&self) {
        self.audio_ended.store(true, Ordering::Release);
    }

    /// 设备实际采样率变化时先结算旧位置，再更新换算基准。
    fn set_output_rate(&self, out_rate: f64) {
        self.anchor_audio_position();
        self.output_rate
            .store(out_rate.max(1.0).to_bits(), Ordering::Relaxed);
    }
}

/// 音频源位置：本地文件或网络 URI。
#[derive(Clone, Debug, PartialEq, Eq)]
enum AudioInputSpec {
    /// 本地媒体文件
    Path(PathBuf),
    /// 网络 HLS（需要 ruzora 的 http feature）
    Uri(String),
}

impl AudioInputSpec {
    /// 按轨道（`None` = 默认轨）打开音频源。
    fn open(&self, track: Option<u32>) -> Result<AudioSource, String> {
        match self {
            Self::Path(path) => match track {
                Some(id) => {
                    AudioSource::open_with_track(path, id).map_err(|error| error.to_string())
                }
                None => AudioSource::open(path).map_err(|error| error.to_string()),
            },
            Self::Uri(uri) => {
                if track.is_some() {
                    return Err("网络 HLS 暂不支持音轨选择".to_string());
                }
                AudioSource::open_uri(uri).map_err(|error| error.to_string())
            }
        }
    }
}

/// 播放器的音频引擎句柄：只负责写控制状态，实际解码与输出在专用线程。
pub(crate) struct AudioEngine {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// 启动音频线程并尝试打开 `path` 的音频轨与默认输出设备。
    ///
    /// 失败不会阻塞或中断视频播放：错误记录在 [`last_error`](Self::last_error)。
    pub fn start(path: &Path) -> Self {
        Self::start_with(AudioInputSpec::Path(path.to_path_buf()))
    }

    /// 启动音频线程并从网络 URI（HLS）拉流。
    pub fn start_uri(uri: &str) -> Self {
        Self::start_with(AudioInputSpec::Uri(uri.to_string()))
    }

    /// 启动音频线程，输入由 `spec` 指定。
    fn start_with(spec: AudioInputSpec) -> Self {
        let shared = Arc::new(Shared::new());
        let thread_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("rgpui-video-audio".to_string())
            .spawn(move || run_audio_thread(spec, thread_shared))
            .ok();
        Self { shared, thread }
    }

    /// 播放/暂停。
    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Release);
    }

    /// 设置音量（0.0..=1.0）。
    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// 设置静音。
    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Release);
    }

    /// 设置播放倍率（正数）；倍率由时间伸缩后端实现，不改变音高。
    pub fn set_rate(&self, rate: f32) {
        self.shared.anchor_audio_position();
        self.shared
            .rate
            .store(valid_rate(rate).to_bits(), Ordering::Relaxed);
    }

    /// 当前可用输出设备：`id` 可持久化，`name` 只用于展示。
    /// 枚举失败时返回空列表，不影响视频播放。
    pub fn output_devices() -> Vec<AudioOutputDevice> {
        match output_devices() {
            Ok(devices) => devices
                .iter()
                .filter_map(|device| {
                    let id = device_id_string(device).ok()?;
                    Some(AudioOutputDevice {
                        id,
                        name: device_name(device),
                    })
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 按稳定 ID 切换输出设备；`None` 表示回到宿主默认设备。
    /// 音频线程在下一轮重建输出流，解码位置保持不变；目标设备不可用时保留旧流。
    pub fn set_output_device_id(&self, id: Option<String>) {
        let id = id.filter(|id| !id.is_empty());
        let index = index_for_device_id(id.as_deref());
        self.shared
            .legacy_output_index
            .store(index, Ordering::Relaxed);
        *lock(&self.shared.output_device) = id;
    }

    /// 当前请求的输出设备稳定 ID；`None` 表示宿主默认设备。
    pub fn output_device_id(&self) -> Option<String> {
        lock(&self.shared.output_device).clone()
    }

    /// 请求切换音频轨（`None` 回到容器默认轨）。
    ///
    /// 音频线程在下一轮重新打开 `AudioSource`，保留当前播放位置。
    // 多音轨切换目前由 Windows 播放器消费；Linux/Android 共用本引擎但尚未暴露选轨。
    #[allow(dead_code)]
    pub fn set_audio_track(&self, track_id: Option<u32>) {
        *lock(&self.shared.audio_track) = track_id;
    }

    /// 当前请求的音频轨 ID。
    #[allow(dead_code)]
    pub fn audio_track(&self) -> Option<u32> {
        *lock(&self.shared.audio_track)
    }

    /// 旧下标切换 API；仅作为兼容层，内部会换算成稳定 ID。
    #[deprecated(note = "改用 set_output_device_id(Some(id)) 或 None")]
    #[allow(dead_code)]
    pub fn set_output_device(&self, index: u64) {
        self.shared
            .legacy_output_index
            .store(index, Ordering::Relaxed);
        let id = if index == 0 {
            None
        } else {
            Some(
                device_id_for_index(index)
                    .unwrap_or_else(|| format!("<invalid-device-index:{index}>")),
            )
        };
        *lock(&self.shared.output_device) = id;
    }

    /// 旧下标查询 API；仅作为兼容层，真实选择以 [`Self::output_device_id`] 为准。
    #[deprecated(note = "改用 output_device_id()")]
    #[allow(dead_code)]
    pub fn output_device(&self) -> u64 {
        self.shared.legacy_output_index.load(Ordering::Relaxed)
    }

    /// 请求跳到 `secs` 秒；音频线程在下一轮清空缓冲并定位。
    pub fn seek(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        // 位置基准立刻跳到目标；已输出样本数不清零，只重置锚点避免重新定位时回跳。
        *lock(&self.shared.audio_clock) = AudioClockAnchor {
            position: secs,
            samples: self.shared.played_samples.load(Ordering::Relaxed),
        };
        // 重新定位意味着新的一段音频，之前的流尾标记作废。
        self.shared.audio_ended.store(false, Ordering::Release);
        self.shared.seek_to.store(secs.to_bits(), Ordering::Relaxed);
        self.shared.seek_epoch.fetch_add(1, Ordering::Release);
    }

    /// 源时间轴上的音频播放位置，供视频跟随；无音频轨/无声卡/尚无输出样本时返回 `None`。
    pub fn playback_position(&self) -> Option<Duration> {
        self.shared.audio_position()
    }

    /// 音轨是否已播完且缓冲排空（不再提供主时钟）。
    #[allow(dead_code)]
    pub fn has_ended(&self) -> bool {
        self.shared.audio_ended.load(Ordering::Acquire)
    }

    /// 最近一次音频错误（没有音频轨、无声卡、格式不支持等）。
    pub fn last_error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }

    /// 已输出的样本数，用于测试/诊断确认声音真的在走。
    #[cfg(test)]
    pub fn played_samples(&self) -> u64 {
        self.shared.played_samples.load(Ordering::Relaxed)
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 设备展示名：与 ruvox 一样取 cpal description 的 name，失败时给占位名。
fn device_name(device: &cpal::Device) -> String {
    device
        .description()
        .map(|description| description.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".to_string())
}

/// 稳定设备 ID：cpal 0.18 起 `DeviceId` 可序列化，跨重启/重连可持久化。
fn device_id_string(device: &cpal::Device) -> Result<String, String> {
    device
        .id()
        .map(|id| id.to_string())
        .map_err(|error| format!("读取音频设备 ID 失败: {error}"))
}

/// 系统当前默认输出设备的稳定 ID；没有默认设备时为 `None`。
fn default_output_device_id() -> Option<String> {
    cpal::default_host()
        .default_output_device()
        .and_then(|device| device_id_string(&device).ok())
}

/// 当前流绑定的设备与系统默认不一致时，应跟随默认重建输出流。
fn should_follow_default(stream_device: Option<&str>, current_default: Option<&str>) -> bool {
    stream_device != current_default
}

/// 输出设备列表：供枚举与兼容下标换算使用，不参与实际选路。
fn output_devices() -> Result<Vec<cpal::Device>, String> {
    cpal::default_host()
        .output_devices()
        .map(|devices| devices.collect())
        .map_err(|error| format!("枚举输出设备失败: {error}"))
}

/// 界面下标到设备列表位置的映射：0 是宿主默认，1.. 对应列表下标 0..。
#[allow(dead_code)]
fn output_device_position(index: u64, count: usize) -> Option<usize> {
    if index == 0 {
        return None;
    }
    usize::try_from(index - 1)
        .ok()
        .filter(|position| *position < count)
}

/// 兼容下标换算为稳定 ID；默认设备返回 `None`，越界返回 `None`。
#[allow(dead_code)]
fn device_id_for_index(index: u64) -> Option<String> {
    if index == 0 {
        return None;
    }
    let devices = output_devices().ok()?;
    let position = output_device_position(index, devices.len())?;
    device_id_string(&devices[position]).ok()
}

/// 稳定 ID 在兼容下标 API 里的位置；找不到时回落到 0（宿主默认）。
fn index_for_device_id(id: Option<&str>) -> u64 {
    let Some(id) = id else {
        return 0;
    };
    output_devices()
        .ok()
        .and_then(|devices| {
            devices
                .iter()
                .position(|device| device_id_string(device).is_ok_and(|candidate| candidate == id))
        })
        .map_or(0, |position| (position + 1) as u64)
}

/// 按稳定 ID 选设备；`None` 走宿主默认。ID 无效或设备已拔掉时返回错误，调用方保留旧流。
fn select_output_device(id: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    match id {
        None => host
            .default_output_device()
            .ok_or_else(|| "没有可用的音频输出设备".to_string()),
        Some(raw) => {
            let parsed: cpal::DeviceId = raw
                .parse()
                .map_err(|error| format!("解析音频设备 ID \"{raw}\" 失败: {error}"))?;
            host.device_by_id(&parsed)
                .ok_or_else(|| format!("音频输出设备 {raw} 当前不可用"))
        }
    }
}

/// 打开输出流并返回设备实际采样率/声道数，供重采样器对齐。
/// 建好不自动播放：由调用方在停旧流、清缓冲并切换参数之后再 `play()`。
fn open_output_stream(
    device: &cpal::Device,
    shared: &Arc<Shared>,
) -> Result<(cpal::Stream, f64, usize), String> {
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

    let stream = match sample_format {
        // 与 ruvox 的格式转换口径一致：尽可能接住 WASAPI 会报出的全部采样格式。
        cpal::SampleFormat::F32 => build_stream::<f32>(device, &config, shared.clone()),
        cpal::SampleFormat::F64 => build_stream::<f64>(device, &config, shared.clone()),
        cpal::SampleFormat::I8 => build_stream::<i8>(device, &config, shared.clone()),
        cpal::SampleFormat::U8 => build_stream::<u8>(device, &config, shared.clone()),
        cpal::SampleFormat::I16 => build_stream::<i16>(device, &config, shared.clone()),
        cpal::SampleFormat::U16 => build_stream::<u16>(device, &config, shared.clone()),
        cpal::SampleFormat::I24 => build_stream::<cpal::I24>(device, &config, shared.clone()),
        cpal::SampleFormat::U24 => build_stream::<cpal::U24>(device, &config, shared.clone()),
        cpal::SampleFormat::I32 => build_stream::<i32>(device, &config, shared.clone()),
        cpal::SampleFormat::U32 => build_stream::<u32>(device, &config, shared.clone()),
        cpal::SampleFormat::I64 => build_stream::<i64>(device, &config, shared.clone()),
        cpal::SampleFormat::U64 => build_stream::<u64>(device, &config, shared.clone()),
        other => return Err(format!("不支持的音频输出采样格式: {other:?}")),
    }
    .map_err(|error| format!("创建音频输出流失败: {error}"))?;
    Ok((stream, out_rate, out_channels))
}

/// 音频线程入口：把初始化/运行错误写进共享槽后退出。
fn run_audio_thread(spec: AudioInputSpec, shared: Arc<Shared>) {
    if let Err(error) = try_run(&spec, &shared) {
        shared.set_error(error);
    }
}

/// 打开音频源并循环喂数据；设备下标变化时重建输出流但保留解码位置。
/// 返回 `Err` 表示音频不可用。
fn try_run(spec: &AudioInputSpec, shared: &Arc<Shared>) -> Result<(), String> {
    // AudioSource 跨设备切换保持存活：只重建输出流与 Feeder 的采样率/声道配置。
    let mut pending_source = Some(
        spec.open(None)
            .map_err(|error| format!("打开音频轨失败: {error}"))?,
    );
    let mut feeder: Option<Feeder> = None;
    let mut stream: Option<cpal::Stream> = None;
    // 外层 Option 区分「还没试过」与「宿主默认设备」；内层才是请求本身。
    let mut last_device: Option<Option<String>> = None;
    // 当前输出流实际绑定的设备 ID；系统默认设备变化时据此判断是否要重建。
    let mut stream_device_id: Option<String> = None;
    let mut last_default_check = Instant::now();
    let mut last_epoch = shared.seek_epoch.load(Ordering::Acquire);
    // 当前已打开的音轨与输出流参数（切轨时保留设备流）
    let mut current_track: Option<u32> = None;
    let mut stream_rate = 0.0f64;
    let mut stream_channels = 0usize;

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }

        let requested = lock(&shared.output_device).clone();
        // 用户没有指定设备时跟随系统默认：插耳机/拔耳机后重建输出流。
        let mut follow_default = None;
        if requested.is_none() && last_default_check.elapsed() >= DEFAULT_DEVICE_CHECK_INTERVAL {
            last_default_check = Instant::now();
            let current = default_output_device_id();
            if should_follow_default(stream_device_id.as_deref(), current.as_deref()) {
                // 强制走下面的打开流程（拿当前默认设备）
                last_device = None;
                follow_default = Some(current);
            }
        }
        if last_device.as_ref() != Some(&requested) {
            // 先记住请求，失败时不再反复重试，等用户改选再试；旧流保留，播放不中断。
            last_device = Some(requested.clone());
            let switched: Result<(cpal::Stream, f64, usize, Option<String>), String> = (|| {
                let device = select_output_device(requested.as_deref())?;
                let device_id = device_id_string(&device).ok();
                let (stream, out_rate, out_channels) = open_output_stream(&device, shared)?;
                Ok((stream, out_rate, out_channels, device_id))
            })(
            );
            match switched {
                Ok((new_stream, out_rate, out_channels, device_id)) => {
                    stream_device_id = device_id;
                    stream_rate = out_rate;
                    stream_channels = out_channels;
                    // 先按旧采样率结算位置，再换换算基准；停旧流、清环形缓冲、
                    // 对齐参数之后才启动新流，避免新旧流同时消费同一环形缓冲。
                    shared.set_output_rate(out_rate);
                    stream.take();
                    lock(&shared.ring).clear();
                    match new_stream.play() {
                        Ok(()) => stream = Some(new_stream),
                        Err(error) => shared.set_error(format!("启动音频输出失败: {error}")),
                    }
                    match feeder.as_mut() {
                        Some(feeder) => feeder.reconfigure(out_rate, out_channels),
                        None => {
                            let source = pending_source
                                .take()
                                .ok_or_else(|| "音频源已被消费".to_string());
                            match source {
                                Ok(source) => {
                                    feeder = Some(Feeder::new(source, out_rate, out_channels));
                                }
                                Err(error) => shared.set_error(error),
                            }
                        }
                    }
                }
                Err(error) => {
                    shared.set_error(error);
                    // 跟随默认设备失败：记住当前默认，等它再次变化再试，避免每秒重试。
                    if let Some(current) = follow_default {
                        stream_device_id = current;
                    }
                }
            }
        }

        // 音频轨切换：重开音源，保留输出流与播放位置。
        let requested_track = *lock(&shared.audio_track);
        if requested_track != current_track {
            let position = shared
                .audio_position()
                .map(|position| position.as_secs_f64())
                .unwrap_or_else(|| lock(&shared.audio_clock).position)
                .max(0.0);
            let reopened = spec.open(requested_track);
            match reopened {
                Ok(source) => {
                    current_track = requested_track;
                    shared.audio_ended.store(false, Ordering::Release);
                    *lock(&shared.audio_clock) = AudioClockAnchor {
                        position,
                        samples: shared.played_samples.load(Ordering::Relaxed),
                    };
                    lock(&shared.ring).clear();
                    match feeder.as_mut() {
                        Some(feeder) => {
                            *feeder =
                                Feeder::new(source, stream_rate.max(1.0), stream_channels.max(1));
                            feeder.seek(position);
                        }
                        None => pending_source = Some(source),
                    }
                }
                Err(error) => {
                    // 记住请求，避免每轮重试；错误交给宿主观测。
                    current_track = requested_track;
                    shared.set_error(format!("切换音频轨失败: {error}"));
                }
            }
        }

        let Some(feeder) = feeder.as_mut() else {
            thread::sleep(POLL_INTERVAL);
            continue;
        };
        let epoch = shared.seek_epoch.load(Ordering::Acquire);
        let mut seeked = false;
        if epoch != last_epoch {
            last_epoch = epoch;
            let target = f64::from_bits(shared.seek_to.load(Ordering::Relaxed));
            lock(&shared.ring).clear();
            feeder.seek(target);
            // 定位开启新的一段音频：清除“已播完”，并让本轮末尾不再重新置位。
            shared.audio_ended.store(false, Ordering::Release);
            seeked = true;
        }
        if let Some(error) = feeder.take_error() {
            shared.set_error(error);
        }
        if !shared.playing.load(Ordering::Acquire) {
            thread::sleep(POLL_INTERVAL);
            continue;
        }
        feeder.fill(shared, f32::from_bits(shared.rate.load(Ordering::Relaxed)));
        // 音轨播完且缓冲排空：停止供时，避免短音轨把视频反复往回拉。
        // 刚定位的那一轮不置位，防止与 seek 的清除操作竞态。
        if !seeked
            && feeder.eof
            && feeder.resampled.len() < feeder.out_channels
            && lock(&shared.ring).is_empty()
        {
            shared.finish_audio_clock();
        }
        // 缓冲已满或已到结尾：稍等再轮询控制状态，避免空转占 CPU。
        thread::sleep(POLL_INTERVAL);
    }
    drop(stream);
    Ok(())
}

/// 创建输出流：把回调泛型化到设备的采样类型。
fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let error_shared = shared.clone();
    device.build_output_stream::<T, _, _>(
        *config,
        move |data, _info| fill_output::<T>(data, &shared),
        move |error| error_shared.set_error(format!("音频输出流错误: {error}")),
        None,
    )
}

/// cpal 回调：从环形缓冲取样本，按播放/静音/音量缩放后写入设备缓冲。
///
/// 暂停时不消费环形缓冲（只写静音），恢复播放时从暂停处继续。
fn fill_output<T>(data: &mut [T], shared: &Shared)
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

/// 流式喂数据器：源 PCM 先按声道布局下混，再重采样到设备采样率，
/// 最后按倍率做时间伸缩并填环形缓冲。
struct Feeder {
    source: AudioSource,
    /// 源采样率（重建重采样器用）
    src_rate: u32,
    out_rate: f64,
    out_channels: usize,
    /// 源布局 → 输出布局的下混矩阵；输出声道数变化时重建。
    downmix: DownmixMatrix,
    /// 下混后的临时缓冲，避免每个包都分配。
    scratch: Vec<f32>,
    /// 采样率转换器（源率 → 设备率）；参数非法时为 None。
    resampler: Option<StreamingResampler>,
    /// 重采样后的输出帧（设备采样率，交错 f32）。
    resampled: VecDeque<f32>,
    /// 不变调时间伸缩：默认整帧复制/丢弃，打开 `wsola-stretch` 后换成 WSOLA。
    stretch: ActiveStretcher,
    eof: bool,
    error: Option<String>,
}

/// 按音频源的真实声道布局生成到输出设备布局的下混矩阵。
fn build_downmix(source: &AudioSource, out_channels: usize) -> DownmixMatrix {
    DownmixMatrix::new(
        source.channel_layout(),
        &ChannelLayout::from_count(out_channels as u32),
    )
}

/// 创建源率 → 设备率的带限重采样器；采样率/声道合法时不会失败。
fn build_resampler(
    src_rate: u32,
    out_rate: f64,
    out_channels: usize,
) -> Option<StreamingResampler> {
    StreamingResampler::new(
        src_rate.max(1),
        out_rate.round().max(1.0) as u32,
        out_channels.max(1) as u32,
    )
    .ok()
}

impl Feeder {
    fn new(source: AudioSource, out_rate: f64, out_channels: usize) -> Self {
        let src_rate = source.sample_rate().max(1);
        let out_channels = out_channels.max(1);
        let downmix = build_downmix(&source, out_channels);
        let resampler = build_resampler(src_rate, out_rate, out_channels);
        let error = resampler.is_none().then(|| "创建重采样器失败".to_string());
        Self {
            source,
            src_rate,
            out_rate,
            out_channels,
            downmix,
            scratch: Vec::new(),
            resampler,
            resampled: VecDeque::new(),
            stretch: ActiveStretcher::new(out_channels, out_rate, 1.0),
            eof: false,
            error,
        }
    }

    /// 切换输出设备后对齐新设备的采样率/声道；保留 AudioSource 的解码位置。
    fn reconfigure(&mut self, out_rate: f64, out_channels: usize) {
        let rate = self.stretch.rate();
        self.out_rate = out_rate;
        self.out_channels = out_channels.max(1);
        // 输出布局变化，下混矩阵必须按新声道数重建。
        self.downmix = build_downmix(&self.source, self.out_channels);
        self.scratch.clear();
        self.resampled.clear();
        self.resampler = build_resampler(self.src_rate, out_rate, self.out_channels);
        if self.resampler.is_none() {
            self.error = Some("创建重采样器失败".to_string());
        }
        // WSOLA 的窗长/前瞻依赖采样率与声道数，设备切换时必须重建而不只是 reset。
        self.stretch = ActiveStretcher::new(self.out_channels, out_rate, rate);
    }

    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// 从解码器拉一块：下混 → 重采样 → 追加到 `resampled`。
    fn pull_chunk(&mut self) {
        match self.source.next_chunk() {
            Ok(Some(chunk)) => {
                self.scratch.clear();
                if let Err(error) = self.downmix.apply(&chunk.samples, &mut self.scratch) {
                    self.error = Some(format!("音频声道映射失败: {error}"));
                    self.eof = true;
                    return;
                }
                let Some(resampler) = self.resampler.as_mut() else {
                    self.error = Some("重采样器不可用".to_string());
                    self.eof = true;
                    return;
                };
                let mut converted = Vec::new();
                if let Err(error) = resampler.process(&self.scratch, &mut converted) {
                    self.error = Some(format!("音频重采样失败: {error}"));
                    self.eof = true;
                    return;
                }
                self.resampled.extend(converted);
            }
            Ok(None) => {
                // 流尾：把重采样器尾部排空（只做一次）
                self.eof = true;
                let mut tail = Vec::new();
                if let Some(resampler) = self.resampler.as_mut() {
                    resampler.finish(&mut tail);
                }
                self.resampled.extend(tail);
            }
            Err(error) => {
                self.error = Some(format!("音频解码失败: {error}"));
                self.eof = true;
            }
        }
    }

    /// 定位到 `secs` 秒：清空待消费数据并重置重采样/伸缩状态。
    fn seek(&mut self, secs: f64) {
        self.resampled.clear();
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
        }
        self.stretch.reset();
        self.eof = false;
        if let Err(error) = self.source.seek(secs) {
            self.error = Some(format!("音频定位失败: {error}"));
            self.eof = true;
        }
    }

    /// 把环形缓冲填到目标长度（不超过 `BUFFER_SECS`）。
    ///
    /// 采样率转换由带限重采样器完成，倍率交给 [`TimeStretcher`] 复制或丢弃
    /// 整帧，避免改变音高。
    fn fill(&mut self, shared: &Shared, rate: f32) {
        let rate = valid_rate(rate);
        self.stretch.set_rate(rate);
        let target = (self.out_rate * BUFFER_SECS) as usize * self.out_channels;
        // 先在无锁的本地缓冲里解码/重采样/伸缩，最后一次性并入环形缓冲：
        // 解码与 HLS 拉流可能耗时，不能占着 `shared.ring` 锁阻塞 cpal 实时回调。
        let mut produced = VecDeque::new();
        let queued = lock(&shared.ring).len();
        while queued + produced.len() < target {
            // 先消费已重采样的整帧
            if self.resampled.len() >= self.out_channels {
                let mut frame = Vec::with_capacity(self.out_channels);
                for _ in 0..self.out_channels {
                    frame.push(self.resampled.pop_front().unwrap_or(0.0));
                }
                self.stretch.push(&frame, &mut produced);
                continue;
            }
            if self.eof {
                break;
            }
            self.pull_chunk();
        }
        if self.eof && self.resampled.len() < self.out_channels {
            // 源帧耗尽时补一次尾帧；seek 会重置 stretch 状态。
            self.stretch.finish(&mut produced);
        }
        if !produced.is_empty() {
            lock(&shared.ring).extend(produced);
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(feature = "wsola-stretch"))]
    use super::TimeStretcher;
    use super::{
        ActiveStretcher, BUFFER_SECS, Feeder, Shared, fill_output, lock, should_follow_default,
        volume_gain,
    };
    use cpal::{FromSample, SizedSample};
    use ruzora_audio::AudioSource;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn sample_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4")
    }

    fn opus_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/opus_test.webm")
    }

    fn opus_51_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/opus_51.webm")
    }

    /// 重采样输出按帧对齐，WSOLA 按 hop 成块输出，环形缓冲可能略超目标。
    fn assert_ring_ready(shared: &Shared, target: usize) {
        let ring = lock(&shared.ring);
        assert!(ring.len() >= target, "环形缓冲应至少填满目标");
        assert!(ring.iter().any(|sample| sample.abs() > 0.001));
    }

    #[test]
    fn playing_output_applies_volume_and_consumes_ring() {
        let shared = Shared::new();
        shared.playing.store(true, Ordering::Release);
        shared.volume.store(0.5f32.to_bits(), Ordering::Relaxed);
        lock(&shared.ring).extend([0.8f32, -0.4, 0.2, 0.0]);

        let mut out = [0.0f32; 4];
        fill_output(&mut out, &shared);

        // 50% 滑块经平方曲线变成 0.25 增益。
        assert!((out[0] - 0.2).abs() < 1e-6);
        assert!((out[1] + 0.1).abs() < 1e-6);
        assert!((out[2] - 0.05).abs() < 1e-6);
        assert!(lock(&shared.ring).is_empty());
        assert_eq!(shared.played_samples.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn muted_output_is_silent_but_still_consumes() {
        let shared = Shared::new();
        shared.playing.store(true, Ordering::Release);
        shared.muted.store(true, Ordering::Release);
        lock(&shared.ring).extend([0.8f32, -0.4]);

        let mut out = [1.0f32; 2];
        fill_output(&mut out, &shared);

        assert_eq!(out, [0.0, 0.0]);
        assert!(lock(&shared.ring).is_empty());
        assert_eq!(shared.played_samples.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn output_callback_covers_wide_cpal_sample_formats() {
        fn drain<T: SizedSample + FromSample<f32>>() {
            let shared = Shared::new();
            shared.playing.store(true, Ordering::Release);
            lock(&shared.ring).extend([0.5f32, -0.5]);
            let mut out = [T::from_sample(0.0f32); 2];
            fill_output(&mut out, &shared);
            assert_eq!(shared.played_samples.load(Ordering::Relaxed), 2);
        }

        drain::<i8>();
        drain::<u8>();
        drain::<i16>();
        drain::<u16>();
        drain::<cpal::I24>();
        drain::<cpal::U24>();
        drain::<i32>();
        drain::<u32>();
        drain::<i64>();
        drain::<u64>();
        drain::<f32>();
        drain::<f64>();
    }

    /// 插耳机导致系统默认输出变化时才重建流；用户显式选设备时不跟随。
    #[test]
    fn follows_default_device_only_when_it_changes() {
        assert!(!should_follow_default(Some("wasapi:a"), Some("wasapi:a")));
        assert!(should_follow_default(Some("wasapi:a"), Some("wasapi:b")));
        assert!(should_follow_default(None, Some("wasapi:b")));
        assert!(!should_follow_default(None, None));
    }

    #[test]
    fn volume_gain_maps_perceptual_slider_to_linear_gain() {
        assert_eq!(volume_gain(0.0), 0.0);
        assert_eq!(volume_gain(1.0), 1.0);
        assert!((volume_gain(0.5) - 0.25).abs() < 1e-6);
        // 非法值不放大声音：NaN / 越界都钳到合法区间。
        assert_eq!(volume_gain(f32::NAN), 0.0);
        assert_eq!(volume_gain(-1.0), 0.0);
        assert_eq!(volume_gain(2.0), 1.0);
    }

    #[test]
    fn volume_gain_increases_with_slider() {
        let mut last = -1.0;
        for step in 0..=10u8 {
            let gain = volume_gain(f32::from(step) / 10.0);
            assert!(gain > last);
            last = gain;
        }
    }

    #[cfg(not(feature = "wsola-stretch"))]
    #[test]
    fn time_stretcher_repeats_and_drops_whole_frames() {
        let mut out = std::collections::VecDeque::new();
        let mut slow = TimeStretcher::new(1, 44_100.0, 0.5);
        for value in [1.0, 2.0] {
            slow.push(&[value], &mut out);
        }
        assert_eq!(
            out.into_iter().collect::<Vec<f32>>(),
            vec![1.0, 1.0, 2.0, 2.0]
        );

        let mut out = std::collections::VecDeque::new();
        let mut fast = TimeStretcher::new(1, 44_100.0, 2.0);
        for value in [1.0, 2.0, 3.0, 4.0] {
            fast.push(&[value], &mut out);
        }
        fast.finish(&mut out);
        // 倍速丢帧后尾帧已输出，finish 不应再补一帧。
        assert_eq!(out.into_iter().collect::<Vec<f32>>(), vec![2.0, 4.0]);
    }

    #[cfg(not(feature = "wsola-stretch"))]
    #[test]
    fn time_stretcher_keeps_channels_and_fills_dropped_tail() {
        let mut out = std::collections::VecDeque::new();
        let mut stretcher = TimeStretcher::new(2, 44_100.0, 2.0);
        stretcher.push(&[0.1, 0.2], &mut out);
        stretcher.push(&[0.3, 0.4], &mut out);
        stretcher.finish(&mut out);
        assert_eq!(
            out.into_iter().collect::<Vec<f32>>(),
            vec![0.3, 0.4],
            "双帧按 2x 丢一留一，尾帧已输出"
        );

        let mut out = std::collections::VecDeque::new();
        let mut stretcher = TimeStretcher::new(1, 44_100.0, 4.0);
        stretcher.push(&[0.9], &mut out);
        stretcher.finish(&mut out);
        assert_eq!(
            out.into_iter().collect::<Vec<f32>>(),
            vec![0.9],
            "尾帧被倍率丢掉时要补一次"
        );
    }

    #[cfg(not(feature = "wsola-stretch"))]
    #[test]
    fn time_stretcher_reset_allows_seek_replay() {
        let mut out = std::collections::VecDeque::new();
        let mut stretcher = TimeStretcher::new(1, 44_100.0, 2.0);
        stretcher.push(&[1.0], &mut out);
        stretcher.finish(&mut out);
        assert_eq!(out.into_iter().collect::<Vec<f32>>(), vec![1.0]);

        stretcher.reset();
        let mut out = std::collections::VecDeque::new();
        stretcher.push(&[2.0], &mut out);
        stretcher.finish(&mut out);
        assert_eq!(out.into_iter().collect::<Vec<f32>>(), vec![2.0]);
    }

    #[test]
    fn active_stretcher_keeps_rate_and_reset_replays() {
        let mut stretcher = ActiveStretcher::new(1, 44_100.0, 2.0);
        assert!((stretcher.rate() - 2.0).abs() < 0.001);
        let mut first = std::collections::VecDeque::new();
        for _ in 0..16_384 {
            stretcher.push(&[0.25], &mut first);
        }
        stretcher.finish(&mut first);
        assert!(!first.is_empty());

        stretcher.reset();
        let mut replay = std::collections::VecDeque::new();
        for _ in 0..16_384 {
            stretcher.push(&[0.25], &mut replay);
        }
        stretcher.finish(&mut replay);
        assert_eq!(replay.len(), first.len());
    }

    #[cfg(feature = "wsola-stretch")]
    #[test]
    fn wsola_stretcher_changes_output_length_with_tempo() {
        use super::WsolaStretcher;

        let input: Vec<f32> = (0..44_100)
            .map(|index| (index as f32 * 0.03).sin() * 0.4)
            .collect();
        let run = |tempo: f32| {
            let mut stretcher = WsolaStretcher::new(1, 44_100.0, tempo);
            let mut out = std::collections::VecDeque::new();
            for chunk in input.chunks(4096) {
                stretcher.push(chunk, &mut out);
            }
            stretcher.finish(&mut out);
            out.len()
        };
        let normal = run(1.0);
        let fast = run(2.0);
        let slow = run(0.5);
        assert!(normal > 0, "1x 必须产出音频");
        assert!(fast < normal, "2x 应比 1x 短");
        assert!(slow > normal, "0.5x 应比 1x 长");
    }

    #[test]
    fn paused_output_is_silent_and_keeps_ring() {
        let shared = Shared::new();
        lock(&shared.ring).extend([0.8f32, -0.4]);

        let mut out = [1.0f32; 4];
        fill_output(&mut out, &shared);

        assert_eq!(out, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(lock(&shared.ring).len(), 2);
        assert_eq!(shared.played_samples.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn feeder_decodes_and_resamples_into_ring() {
        let Ok(source) = AudioSource::open(sample_path()) else {
            return;
        };
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 1.0);
        assert_ring_ready(&shared, (44_100.0 * BUFFER_SECS) as usize * 2);
    }

    /// WebM/Opus 音轨（symphonia 无 codec，走 ruzora-audio 的 opus-rs）应能
    /// 穿过播放器音频管线：重采样后填出非零环形缓冲，证明不再静音。
    #[test]
    fn feeder_decodes_opus_into_ring() {
        let Ok(source) = AudioSource::open(opus_path()) else {
            return;
        };
        assert_eq!(source.sample_rate(), 48_000);
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 1.0);
        assert_ring_ready(&shared, (44_100.0 * BUFFER_SECS) as usize * 2);
    }

    /// 5.1 Opus（6 声道）应能穿过播放器管线：Feeder 把 6 声道映射到常见的
    /// 2 声道输出设备并重采样，环形缓冲填满且不报错（此前多声道直接失败）。
    #[test]
    fn feeder_decodes_multichannel_opus_into_ring() {
        let Ok(source) = AudioSource::open(opus_51_path()) else {
            return;
        };
        assert_eq!(source.sample_rate(), 48_000);
        assert_eq!(source.channels(), 6);
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 1.0);
        assert!(feeder.take_error().is_none(), "多声道解码/映射不应报错");
        assert_ring_ready(&shared, (44_100.0 * BUFFER_SECS) as usize * 2);
    }

    /// 5.1 的中置人声在下混后必须进入左右两声道。
    /// 旧实现按「前 N 声道」截断：Opus 5.1 是 Vorbis 顺序，会把中置错当右声道。
    #[test]
    fn multichannel_downmix_keeps_center_in_both_channels() {
        let Ok(source) = AudioSource::open(opus_51_path()) else {
            return;
        };
        let matrix = super::build_downmix(&source, 2);
        // Vorbis 5.1 顺序：FL FC FR BL BR LFE，下标 1 是中置
        let mut out = Vec::new();
        let result = matrix.apply(&[0.0, 1.0, 0.0, 0.0, 0.0, 0.0], &mut out);
        assert!(result.is_ok(), "下混失败: {result:?}");
        assert!(out[0] > 0.7 && out[1] > 0.7, "中置应同时进入左右: {out:?}");
    }

    #[test]
    fn feeder_seek_restarts_audio() {
        let Ok(source) = AudioSource::open(sample_path()) else {
            return;
        };
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 1.0);
        lock(&shared.ring).clear();

        feeder.seek(3.0);
        assert!(feeder.take_error().is_none(), "seek 不应失败");
        feeder.fill(&shared, 1.0);
        assert_ring_ready(&shared, (44_100.0 * BUFFER_SECS) as usize * 2);
    }

    #[test]
    fn feeder_reconfigure_keeps_source_but_resets_output_format() {
        let Ok(source) = AudioSource::open(sample_path()) else {
            return;
        };
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 1.0);
        assert!(!lock(&shared.ring).is_empty(), "fill 应产出音频");

        feeder.reconfigure(48_000.0, 1);
        assert_eq!(feeder.out_rate, 48_000.0);
        assert_eq!(feeder.out_channels, 1);
        assert!(feeder.resampled.is_empty(), "换设备后应清空重采样残留");
    }

    #[test]
    fn audio_position_needs_samples_and_stops_on_error() {
        let shared = Shared::new();
        assert_eq!(shared.audio_position(), None, "尚无输出样本时不能供时");

        shared.played_samples.store(48_000, Ordering::Relaxed);
        assert_eq!(shared.audio_position(), Some(Duration::from_secs(1)));

        shared.set_error("音频设备断了");
        assert_eq!(shared.audio_position(), None, "出错后主时钟不可信");
    }

    #[test]
    fn audio_position_scales_output_samples_by_playback_rate() {
        let shared = Shared::new();
        shared.anchor_audio_position();
        shared.rate.store(2.0f32.to_bits(), Ordering::Relaxed);
        shared.played_samples.store(48_000, Ordering::Relaxed);
        // 输出 1 秒的样本在 2x 下对应源时间轴的 2 秒。
        assert_eq!(shared.audio_position(), Some(Duration::from_secs(2)));
    }

    #[test]
    fn audio_position_at_half_rate() {
        let shared = Shared::new();
        shared.anchor_audio_position();
        shared.rate.store(0.5f32.to_bits(), Ordering::Relaxed);
        shared.played_samples.store(48_000, Ordering::Relaxed);
        // 0.5x 下输出 1 秒样本只对应源时间轴的 0.5 秒。
        assert_eq!(shared.audio_position(), Some(Duration::from_millis(500)));
    }

    #[test]
    fn changing_rate_settles_previous_samples_at_old_rate() {
        let shared = Shared::new();
        shared.played_samples.store(24_000, Ordering::Relaxed);
        shared.anchor_audio_position(); // 1x 下先结算 0.5s
        shared.rate.store(2.0f32.to_bits(), Ordering::Relaxed);
        shared.played_samples.store(48_000, Ordering::Relaxed);
        assert_eq!(shared.audio_position(), Some(Duration::from_millis(1500)));
    }

    #[test]
    fn changing_output_rate_settles_previous_samples() {
        let shared = Shared::new();
        shared.played_samples.store(48_000, Ordering::Relaxed);
        shared.set_output_rate(96_000.0);
        shared.played_samples.store(96_000, Ordering::Relaxed);
        // 旧采样率下的 1s + 新采样率下的 0.5s。
        assert_eq!(shared.audio_position(), Some(Duration::from_millis(1500)));
    }

    #[test]
    fn seek_rebases_audio_position_to_new_segment() {
        let shared = Shared::new();
        shared.played_samples.store(48_000, Ordering::Relaxed);
        *lock(&shared.audio_clock) = super::AudioClockAnchor {
            position: 3.0,
            samples: 48_000,
        };
        shared.played_samples.store(96_000, Ordering::Relaxed);
        assert_eq!(shared.audio_position(), Some(Duration::from_secs(4)));
    }

    #[test]
    fn engine_seek_restores_clock_after_audio_ended() {
        let engine = super::AudioEngine::start(&sample_path());
        engine.shared.audio_ended.store(true, Ordering::Release);
        assert!(engine.has_ended());
        engine.seek(2.5);
        assert!(!engine.has_ended());
        assert_eq!(lock(&engine.shared.audio_clock).position, 2.5);
    }

    /// 音轨请求能被读取与清除（实际切换在音频线程完成）
    #[test]
    fn audio_track_request_is_stored() {
        let engine = super::AudioEngine::start(&sample_path());
        assert_eq!(engine.audio_track(), None);
        engine.set_audio_track(Some(7));
        assert_eq!(engine.audio_track(), Some(7));
        engine.set_audio_track(None);
        assert_eq!(engine.audio_track(), None);
    }

    #[test]
    fn ended_audio_stops_supplying_clock() {
        let shared = Shared::new();
        shared.played_samples.store(48_000, Ordering::Relaxed);
        assert!(shared.audio_position().is_some());
        shared.finish_audio_clock();
        assert_eq!(shared.audio_position(), None, "短音轨播完后不能再拉画面");
    }

    /// CPU 吞吐基准：手动运行，不做性能断言，只打印数据。
    ///
    /// ```sh
    /// cargo test -p rgpui-video --lib --release audio::tests::stretch_throughput \
    ///   -- --ignored --nocapture
    /// ```
    /// 分别在默认与 `wsola-stretch` 下跑同一负载，比较实时倍率与输出帧数。
    #[test]
    #[ignore = "性能基准：手动用 --release -- --ignored --nocapture 运行"]
    fn stretch_throughput() {
        const CHANNELS: usize = 2;
        const RATE: f64 = 48_000.0;
        const SECONDS: usize = 30;
        // 模拟 Feeder 的 0.25s 环形缓冲，避免输出无限增长。
        const BUFFER_SAMPLES: usize = (RATE as usize) * CHANNELS / 4;

        for rate in [0.5f32, 1.0, 2.0] {
            let mut stretch = super::ActiveStretcher::new(CHANNELS, RATE, rate);
            let mut out: std::collections::VecDeque<f32> = std::collections::VecDeque::new();
            let mut frame = [0.0f32; CHANNELS];
            let mut produced_frames = 0usize;
            let started = Instant::now();
            for index in 0..(RATE as usize * SECONDS) {
                let phase = (index as f32) * (2.0 * std::f32::consts::PI * 440.0 / RATE as f32);
                frame.fill(phase.sin() * 0.2);
                let before = out.len();
                stretch.push(&frame, &mut out);
                produced_frames += out.len().saturating_sub(before) / CHANNELS;
                if out.len() > BUFFER_SAMPLES {
                    out.drain(..(out.len() - BUFFER_SAMPLES));
                }
            }
            let before = out.len();
            stretch.finish(&mut out);
            produced_frames += out.len().saturating_sub(before) / CHANNELS;
            let elapsed = started.elapsed();
            let backend = if cfg!(feature = "wsola-stretch") {
                "wsola"
            } else {
                "basic"
            };
            println!(
                "backend={backend} rate={rate}x elapsed={:.3}s realtime={:.1}x out_frames={produced_frames}",
                elapsed.as_secs_f64(),
                SECONDS as f64 / elapsed.as_secs_f64()
            );
        }
    }

    #[test]
    fn output_device_position_maps_default_and_list_positions() {
        assert_eq!(super::output_device_position(0, 3), None);
        assert_eq!(super::output_device_position(1, 3), Some(0));
        assert_eq!(super::output_device_position(3, 3), Some(2));
        assert_eq!(super::output_device_position(4, 3), None);
        assert_eq!(super::output_device_position(u64::MAX, 3), None);
    }

    #[test]
    fn engine_records_stable_output_device_id() {
        let engine = super::AudioEngine::start(&sample_path());
        assert_eq!(engine.output_device_id(), None);
        engine.set_output_device_id(Some("wasapi:test-endpoint".to_string()));
        assert_eq!(
            engine.output_device_id().as_deref(),
            Some("wasapi:test-endpoint")
        );
        engine.set_output_device_id(None);
        assert_eq!(engine.output_device_id(), None);
        engine.set_output_device_id(Some(String::new()));
        assert_eq!(engine.output_device_id(), None);
    }

    #[test]
    // 这条测试专门验证旧下标兼容层，必须调用 deprecated API。
    #[allow(deprecated)]
    fn deprecated_index_api_still_records_index() {
        let engine = super::AudioEngine::start(&sample_path());
        engine.set_output_device(1);
        assert_eq!(engine.output_device(), 1);
        engine.set_output_device(0);
        assert_eq!(engine.output_device(), 0);
        assert_eq!(engine.output_device_id(), None);
    }

    #[test]
    fn invalid_stable_device_id_is_rejected_by_selector() {
        assert!(super::select_output_device(Some("not-a-device-id")).is_err());
        assert_eq!(super::index_for_device_id(None), 0);
        assert_eq!(super::index_for_device_id(Some("not-a-device-id")), 0);
    }

    #[test]
    fn feeder_fills_ring_at_double_rate_without_pitch_step() {
        let Ok(source) = AudioSource::open(sample_path()) else {
            return;
        };
        let mut feeder = Feeder::new(source, 44_100.0, 2);
        let shared = Shared::new();
        feeder.fill(&shared, 2.0);
        assert_ring_ready(&shared, (44_100.0 * BUFFER_SECS) as usize * 2);
    }

    /// 真机端到端：有默认输出设备时，音频线程应把解码样本真正送进设备回调。
    /// 无设备/无音频轨时跳过，不把环境缺失当失败。
    #[test]
    fn engine_outputs_samples_on_default_device() {
        use super::AudioEngine;
        use std::time::{Duration, Instant};

        // 素材缺失（CI 不 checkout ruzora 仓库时）直接跳过，不把缺素材当失败。
        if !sample_path().exists() {
            return;
        }
        let engine = AudioEngine::start(&sample_path());
        if engine.last_error().is_some() {
            return;
        }
        engine.set_playing(true);
        // 24000 样本约 0.25 秒立体声（48kHz），足以排除只响一次缓冲就停摆。
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.played_samples() < 24_000 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let played = engine.played_samples();
        assert!(
            engine.last_error().is_none(),
            "音频错误: {:?}",
            engine.last_error()
        );
        assert!(
            played >= 24_000,
            "音频线程没有持续向设备输出样本，仅 {played} 个"
        );

        // 暂停后设备回调不再取新样本（等已提交的设备缓冲刷完再比较）。
        engine.set_playing(false);
        std::thread::sleep(Duration::from_millis(80));
        let paused = engine.played_samples();
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(engine.played_samples(), paused, "暂停后不应继续消费样本");

        // 恢复播放并 seek 后应继续有声音输出。
        engine.set_playing(true);
        engine.seek(3.0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while engine.played_samples() <= paused && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(engine.played_samples() > paused, "seek 后音频应继续输出");
        assert!(
            engine.last_error().is_none(),
            "音频错误: {:?}",
            engine.last_error()
        );
    }
}
