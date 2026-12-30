//! cpal 音频采集：设备解析、系统回环 / 麦克风流、热插拔与混音落盘。
//!
//! 录制过程中每秒重查一次设备列表：新出现的输出/输入设备自动接入混音，
//! 消失的设备移除（缺的时长由时间线补静音）；「跟随系统默认输出」在默认
//! 设备切换时会换到新设备，录音文件不中断、不换段。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Data, Device, FromSample, SampleFormat, SizedSample, StreamConfig};
use ruzora_audio::{ChannelLayout, DownmixMatrix, StreamingResampler};

use crate::clock::RecordingClock;
use crate::config::{AudioRecordConfig, AudioSource, RecorderError, RecordingSummary};
use crate::sink::{AudioSink, create_sink};
use crate::timeline::MixTimeline;

/// 设备重查间隔：插拔设备 / 默认输出切换的感知延迟上限。
const DEVICE_REFRESH: Duration = Duration::from_millis(1000);
/// 主循环轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 每块输出帧数（10ms @ 48 kHz）。
const BLOCK_FRAMES: usize = 480;

/// 一次正在进行的录音：后台线程负责采集 / 混音 / 写盘，调用方只持有控制句柄。
///
/// 用法：
/// ```ignore
/// let recording = rgpui_recorder::record_audio(AudioRecordConfig::new("out.wav"))?;
/// // ... 其它事情 ...
/// let summary = recording.stop()?;
/// ```
pub struct Recording {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Result<RecordingSummary, RecorderError>>>,
    started: Instant,
}

impl Recording {
    /// 停止录音并等待文件封口，返回录制摘要。
    pub fn stop(mut self) -> Result<RecordingSummary, RecorderError> {
        self.shared.stop.store(true, Ordering::Release);
        let Some(handle) = self.thread.take() else {
            return Err(RecorderError::Backend("录音已停止".to_string()));
        };
        handle
            .join()
            .map_err(|_| RecorderError::Backend("录音线程异常退出".to_string()))?
    }

    /// 已录制时长。
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// 当前绑定的设备名列表（会随热插拔变化，可用于界面展示）。
    pub fn active_devices(&self) -> Vec<String> {
        lock(&self.shared.active).clone()
    }

    /// 是否仍在录制。
    pub fn is_recording(&self) -> bool {
        !self.shared.stop.load(Ordering::Relaxed)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 调用线程与录音线程共享的状态。
pub(crate) struct Shared {
    pub(crate) stop: AtomicBool,
    pub(crate) active: Mutex<Vec<String>>,
    pub(crate) switches: AtomicU32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 开始录音：封装设备枚举、回环 / 麦克风采集、重采样混音、动态设备切换与 WAV 落盘。
pub fn record_audio(config: AudioRecordConfig) -> Result<Recording, RecorderError> {
    config.validate()?;

    let sink = create_sink(
        &config.output,
        config.format,
        config.sample_rate,
        config.channels,
    )?;
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        active: Mutex::new(Vec::new()),
        switches: AtomicU32::new(1),
    });
    let (init_tx, init_rx) = mpsc::channel();
    let thread_shared = Arc::clone(&shared);
    let thread = thread::Builder::new()
        .name("rgpui-recorder".to_string())
        .spawn(move || run_recorder(config, sink, thread_shared, init_tx))
        .map_err(|error| RecorderError::Backend(format!("启动录音线程失败: {error}")))?;

    match init_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = thread.join();
            return Err(error);
        }
        Err(_) => {
            let _ = thread.join();
            return Err(RecorderError::Backend("录音线程在初始化前退出".to_string()));
        }
    }

    Ok(Recording {
        shared,
        thread: Some(thread),
        started: Instant::now(),
    })
}

/// 录音线程：初始开流 → 循环（热插拔重查 + 抽数据 + 按时钟混音写盘）→ 收尾。
fn run_recorder(
    config: AudioRecordConfig,
    mut sink: Box<dyn AudioSink>,
    shared: Arc<Shared>,
    init_tx: mpsc::Sender<Result<(), RecorderError>>,
) -> Result<RecordingSummary, RecorderError> {
    let clock = RecordingClock::new(config.sample_rate);
    let mut capture = match AudioCapture::open(
        config.source.clone(),
        config.sample_rate,
        usize::from(config.channels),
        &shared,
    ) {
        Ok(capture) => capture,
        Err(error) => {
            let _ = init_tx.send(Err(error.clone()));
            return Err(error);
        }
    };
    let _ = init_tx.send(Ok(()));

    let mut rendered_frames: u64 = 0;
    let mut block = Vec::new();
    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        capture.poll();
        let due = clock.audio_frames();
        while rendered_frames + BLOCK_FRAMES as u64 <= due {
            capture.render(BLOCK_FRAMES, &mut block);
            sink.write(&block)?;
            rendered_frames += BLOCK_FRAMES as u64;
        }
        thread::sleep(POLL_INTERVAL);
    }

    // 收尾：补齐最后不足一块的时长，再封口文件。
    capture.poll();
    let due = clock.audio_frames();
    let remaining = due.saturating_sub(rendered_frames);
    if remaining > 0 {
        capture.render(remaining as usize, &mut block);
        sink.write(&block)?;
    }
    sink.finish()?;

    Ok(RecordingSummary {
        path: config.output,
        duration: clock.elapsed(),
        sample_rate: config.sample_rate,
        channels: config.channels,
        device_switches: capture.switches(),
    })
}

/// 音频采集会话：设备热插拔重查 + 逐路重采样 + 时间线混音。
/// 纯录音与录屏配音共用同一套实现。
pub(crate) struct AudioCapture {
    source: AudioSource,
    out_rate: u32,
    out_channels: usize,
    live: HashMap<String, LiveSource>,
    timeline: MixTimeline,
    last_refresh: Instant,
    switches: u32,
    shared: Arc<Shared>,
}

impl AudioCapture {
    /// 打开当前来源对应的设备并建好时间线；无任何可用设备时返回错误。
    pub(crate) fn open(
        source: AudioSource,
        out_rate: u32,
        out_channels: usize,
        shared: &Arc<Shared>,
    ) -> Result<Self, RecorderError> {
        let targets = resolve_targets(&source)?;
        let mut live = HashMap::new();
        for target in targets {
            if let Ok(capture) = open_source(&target, out_rate, out_channels) {
                live.insert(target.key, capture);
            }
        }
        if live.is_empty() {
            return Err(RecorderError::Backend(format!(
                "没有可用的采集设备（来源：{}）",
                source.describe()
            )));
        }
        publish_active(shared, &live);
        Ok(Self {
            source,
            out_rate,
            out_channels,
            live,
            timeline: MixTimeline::new(out_channels),
            last_refresh: Instant::now(),
            switches: 0,
            shared: Arc::clone(shared),
        })
    }

    /// 每轮轮询：每秒重查设备、抽干采集缓冲。
    pub(crate) fn poll(&mut self) {
        if self.last_refresh.elapsed() >= DEVICE_REFRESH {
            self.last_refresh = Instant::now();
            if let Ok(targets) = resolve_targets(&self.source)
                && sync_live(
                    &mut self.live,
                    &mut self.timeline,
                    targets,
                    self.out_rate,
                    self.out_channels,
                )
            {
                self.switches = self.switches.saturating_add(1);
                self.shared.switches.store(self.switches, Ordering::Relaxed);
                publish_active(&self.shared, &self.live);
            }
        }
        drain_sources(&mut self.live, &mut self.timeline);
    }

    /// 生成 `frames` 帧混音（不足补静音）。
    pub(crate) fn render(&mut self, frames: usize, out: &mut Vec<f32>) {
        self.timeline.render(frames, out);
    }

    /// 录制期间发生过的设备变更次数。
    pub(crate) fn switches(&self) -> u32 {
        self.switches
    }
}

/// 设备类别：输出设备走回环，输入设备走麦克风采集。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceKind {
    Output,
    Input,
}

/// 一个待采集的设备。
struct TargetDevice {
    /// 跨刷新稳定的键（优先 cpal 稳定 `DeviceId`，取不到时退回设备名）。
    key: String,
    name: String,
    kind: DeviceKind,
    device: Device,
}

/// 一路已打开的采集源。
struct LiveSource {
    /// cpal 流必须保持存活，drop 即停流。
    _stream: cpal::Stream,
    rx: mpsc::Receiver<Vec<f32>>,
    downmix: DownmixMatrix,
    resampler: StreamingResampler,
    name: String,
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|description| description.name().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string())
}

fn device_key(device: &Device) -> String {
    device
        .id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| device_name(device))
}

fn target_of(device: Device, kind: DeviceKind) -> TargetDevice {
    let name = device_name(&device);
    let key = device_key(&device);
    TargetDevice {
        key,
        name,
        kind,
        device,
    }
}

/// 按来源模式解析当前应采集的设备集合。
fn resolve_targets(source: &AudioSource) -> Result<Vec<TargetDevice>, RecorderError> {
    let host = cpal::default_host();
    let mut targets = Vec::new();
    match source {
        AudioSource::SystemDefault => {
            if let Some(device) = host.default_output_device() {
                targets.push(target_of(device, DeviceKind::Output));
            }
        }
        AudioSource::Microphone => {
            if let Some(device) = host.default_input_device() {
                targets.push(target_of(device, DeviceKind::Input));
            }
        }
        AudioSource::AllOutputs => {
            let devices = host
                .output_devices()
                .map_err(|error| RecorderError::Backend(format!("枚举输出设备失败: {error}")))?;
            targets.extend(devices.map(|device| target_of(device, DeviceKind::Output)));
        }
        AudioSource::AllDevices => {
            let outputs = host
                .output_devices()
                .map_err(|error| RecorderError::Backend(format!("枚举输出设备失败: {error}")))?;
            targets.extend(outputs.map(|device| target_of(device, DeviceKind::Output)));
            let inputs = host
                .input_devices()
                .map_err(|error| RecorderError::Backend(format!("枚举输入设备失败: {error}")))?;
            targets.extend(inputs.map(|device| target_of(device, DeviceKind::Input)));
        }
        AudioSource::Device(id) => {
            let mut found = None;
            if let Ok(outputs) = host.output_devices() {
                for device in outputs {
                    if device_key(&device) == *id {
                        found = Some(target_of(device, DeviceKind::Output));
                        break;
                    }
                }
            }
            if found.is_none()
                && let Ok(inputs) = host.input_devices()
            {
                for device in inputs {
                    if device_key(&device) == *id {
                        found = Some(target_of(device, DeviceKind::Input));
                        break;
                    }
                }
            }
            if let Some(target) = found {
                targets.push(target);
            }
        }
    }
    Ok(targets)
}

/// 按最新目标集合增删采集源；返回是否发生了变化。
fn sync_live(
    live: &mut HashMap<String, LiveSource>,
    timeline: &mut MixTimeline,
    targets: Vec<TargetDevice>,
    out_rate: u32,
    out_channels: usize,
) -> bool {
    let wanted: HashSet<&str> = targets.iter().map(|target| target.key.as_str()).collect();
    let mut changed = false;

    let removed: Vec<String> = live
        .keys()
        .filter(|key| !wanted.contains(key.as_str()))
        .cloned()
        .collect();
    for key in removed {
        live.remove(&key);
        timeline.remove(&key);
        changed = true;
    }

    for target in targets {
        if live.contains_key(&target.key) {
            continue;
        }
        if let Ok(source) = open_source(&target, out_rate, out_channels) {
            live.insert(target.key.clone(), source);
            changed = true;
        }
    }
    changed
}

fn publish_active(shared: &Shared, live: &HashMap<String, LiveSource>) {
    let names = live.values().map(|source| source.name.clone()).collect();
    *lock(&shared.active) = names;
}

/// 打开一路采集流：输出设备走回环（以输入流打开），输入设备直接采集。
fn open_source(
    target: &TargetDevice,
    out_rate: u32,
    out_channels: usize,
) -> Result<LiveSource, RecorderError> {
    let supported = match target.kind {
        DeviceKind::Output => target.device.default_output_config(),
        DeviceKind::Input => target.device.default_input_config(),
    }
    .map_err(|error| RecorderError::Backend(format!("读取设备配置失败: {error}")))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let src_rate = config.sample_rate;
    let src_channels = config.channels;
    if src_rate == 0 || src_channels == 0 {
        return Err(RecorderError::Backend("设备采样配置非法".to_string()));
    }

    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let stream = build_input_stream(&target.device, &config, sample_format, tx, &target.name)?;
    stream
        .play()
        .map_err(|error| RecorderError::Backend(format!("启动采集流失败: {error}")))?;

    let downmix = DownmixMatrix::new(
        &ChannelLayout::from_count(u32::from(src_channels)),
        &ChannelLayout::from_count(out_channels as u32),
    );
    let resampler = StreamingResampler::new(src_rate, out_rate, out_channels as u32)
        .map_err(|error| RecorderError::Backend(format!("创建重采样器失败: {error}")))?;

    Ok(LiveSource {
        _stream: stream,
        rx,
        downmix,
        resampler,
        name: target.name.clone(),
    })
}

/// 按设备采样格式分发到泛型输入流构造器。
fn build_input_stream(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    tx: mpsc::Sender<Vec<f32>>,
    name: &str,
) -> Result<cpal::Stream, RecorderError> {
    match format {
        SampleFormat::F32 => build_typed_stream::<f32>(device, config, format, tx, name),
        SampleFormat::F64 => build_typed_stream::<f64>(device, config, format, tx, name),
        SampleFormat::I8 => build_typed_stream::<i8>(device, config, format, tx, name),
        SampleFormat::U8 => build_typed_stream::<u8>(device, config, format, tx, name),
        SampleFormat::I16 => build_typed_stream::<i16>(device, config, format, tx, name),
        SampleFormat::U16 => build_typed_stream::<u16>(device, config, format, tx, name),
        SampleFormat::I24 => build_typed_stream::<cpal::I24>(device, config, format, tx, name),
        SampleFormat::U24 => build_typed_stream::<cpal::U24>(device, config, format, tx, name),
        SampleFormat::I32 => build_typed_stream::<i32>(device, config, format, tx, name),
        SampleFormat::U32 => build_typed_stream::<u32>(device, config, format, tx, name),
        SampleFormat::I64 => build_typed_stream::<i64>(device, config, format, tx, name),
        SampleFormat::U64 => build_typed_stream::<u64>(device, config, format, tx, name),
        other => Err(RecorderError::Backend(format!(
            "不支持的采样格式: {other:?}"
        ))),
    }
}

/// 构造输入流：回调里把任意采样格式转成 f32，经有界通道交给录音线程。
fn build_typed_stream<T>(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    tx: mpsc::Sender<Vec<f32>>,
    name: &str,
) -> Result<cpal::Stream, RecorderError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let error_name = name.to_string();
    device
        .build_input_stream_raw(
            *config,
            format,
            move |data: &Data, _info: &cpal::InputCallbackInfo| {
                let Some(slice) = data.as_slice::<T>() else {
                    return;
                };
                let samples: Vec<f32> = slice
                    .iter()
                    .map(|sample| sample.to_sample::<f32>())
                    .collect();
                let _ = tx.send(samples);
            },
            move |error| eprintln!("音频采集流错误（{error_name}）: {error}"),
            None,
        )
        .map_err(|error| RecorderError::Backend(format!("创建采集流失败: {error}")))
}

/// 把各路采集缓冲抽干：下混 + 重采样到输出格式，推进时间线。
fn drain_sources(live: &mut HashMap<String, LiveSource>, timeline: &mut MixTimeline) {
    let mut downmixed = Vec::new();
    let mut converted = Vec::new();
    for (key, source) in live.iter_mut() {
        while let Ok(samples) = source.rx.try_recv() {
            downmixed.clear();
            if source.downmix.apply(&samples, &mut downmixed).is_err() {
                continue;
            }
            converted.clear();
            if source
                .resampler
                .process(&downmixed, &mut converted)
                .is_err()
            {
                continue;
            }
            timeline.push(key, &converted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 有可用输出设备时验证完整录音链路（回环采集 → 混音 → WAV 落盘）；
    /// 无设备环境跳过，不把声卡可用性当硬失败。
    #[test]
    fn record_system_audio_when_device_available() {
        let path = std::env::temp_dir().join("rgpui-recorder-smoke.wav");
        let Ok(recording) = crate::record_system_audio(&path) else {
            eprintln!("无可用输出设备，跳过录音 smoke test");
            return;
        };
        thread::sleep(Duration::from_millis(300));
        let stopped = recording.stop();
        assert!(stopped.is_ok(), "停止录音失败: {stopped:?}");
        let Ok(summary) = stopped else { return };
        assert!(
            summary.duration >= Duration::from_millis(200),
            "录了 300ms 至少应写出 200ms: {:?}",
            summary.duration
        );
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        assert!(size > 44, "WAV 应有数据块: {size} 字节");
        let _ = std::fs::remove_file(&path);
    }
}
